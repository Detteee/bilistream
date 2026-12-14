//! Server-side stream lists for the 直播与预告 panel.
//!
//! Each list (configured channels, optionally extended with Holodex favorites) is
//! rebuilt from the last backstop items, the items discovery found and recently
//! live items, corrected by the `videos.list` store, Twitch GQL, and Niconico
//! channel listing pages. YouTube, Twitch GQL and Niconico listings drive the
//! updates: discovery, the store, Twitch and Niconico liveness and config
//! commits call `wake()`, and a rebuild that changes the panel's content
//! publishes `events::HOLODEX`. Holodex is a one-minute backstop. A list is
//! kept only while someone reads it (a 10-min lease).

pub(crate) mod facts;
mod filters;
use crate::config::{load_config, Config};
use crate::plugins::stream_item::StreamItem;
use crate::webui::events;
use facts::{list_content, StreamListFacts};
pub(crate) use filters::filter_streams;
use std::collections::hash_map::DefaultHasher;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

/// A list nobody requested for this long goes idle.
const LEASE: Duration = Duration::from_secs(10 * 60);
/// A leased list is rebuilt at least this often, which keeps its IDs wanted
/// in the store and drops items past the horizon.
const KEEP_WANTED: Duration = Duration::from_secs(5 * 60);
const HOLODEX_EVERY: Duration = Duration::from_secs(60);
/// Forced and input-change fetches stay at least this far apart.
const FORCE_GAP: Duration = Duration::from_secs(10);
const DEBOUNCE: Duration = Duration::from_secs(1);
const TICK: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ListKind {
    Channels,
    Favorites,
}

impl ListKind {
    pub(crate) fn source(self) -> &'static str {
        match self {
            ListKind::Channels => "channels",
            ListKind::Favorites => "favorites",
        }
    }
}

/// What a list serves: corrected, filtered items, before any consumer's mapping.
pub(crate) struct StreamListSnapshot {
    pub(crate) items: Vec<StreamItem>,
    /// When Holodex last answered for this list; `None` before any success.
    pub(crate) holodex_ok_at: Option<Instant>,
    /// The Holodex cadence this build ran on (`holodex_every`).
    pub(crate) holodex_every: Duration,
}

struct HolodexFetch {
    items: Vec<StreamItem>,
    /// Favorites: the channel IDs Holodex listed as favorites.
    favorites: HashSet<String>,
}

#[derive(Default)]
struct ListState {
    /// Last successful fetch, and when it answered.
    holodex: Option<HolodexFetch>,
    holodex_ok_at: Option<Instant>,
    /// Last fetch attempt, successful or not, and its inputs hash.
    attempt: Option<(Instant, u64)>,
    /// The last failed fetch's message, served while there are no items.
    last_error: Option<String>,
    built_at: Option<Instant>,
    /// The display facts last announced over SSE.
    published: Option<Vec<StreamListFacts>>,
    /// Warn once per failure streak, then debug.
    failing: bool,
}

struct List {
    /// One build at a time.
    state: tokio::sync::Mutex<ListState>,
    /// Readable while a build runs.
    snapshot: std::sync::RwLock<Option<Arc<StreamListSnapshot>>>,
    leased_until: std::sync::Mutex<Option<Instant>>,
}

impl List {
    fn new() -> Self {
        List {
            state: tokio::sync::Mutex::new(ListState::default()),
            snapshot: std::sync::RwLock::new(None),
            leased_until: std::sync::Mutex::new(None),
        }
    }

    fn snapshot(&self) -> Option<Arc<StreamListSnapshot>> {
        self.snapshot
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn set_snapshot(&self, snapshot: Option<Arc<StreamListSnapshot>>) {
        *self.snapshot.write().unwrap_or_else(|e| e.into_inner()) = snapshot;
    }

    fn lease(&self) -> Option<Instant> {
        *self.leased_until.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Extends the lease; returns whether it was still running.
    fn extend_lease(&self, now: Instant) -> bool {
        let mut until = self.leased_until.lock().unwrap_or_else(|e| e.into_inner());
        let was = leased(*until, now);
        *until = Some(now + LEASE);
        was
    }
}

static CHANNELS: LazyLock<List> = LazyLock::new(List::new);
static FAVORITES: LazyLock<List> = LazyLock::new(List::new);
/// `notify_one` keeps one permit while the worker is busy.
static WAKE: Notify = Notify::const_new();

fn list(kind: ListKind) -> &'static List {
    match kind {
        ListKind::Channels => &CHANNELS,
        ListKind::Favorites => &FAVORITES,
    }
}

fn holodex_every(_usable_yt: bool) -> Duration {
    HOLODEX_EVERY
}

fn holodex_due(
    attempt: Option<(Instant, u64)>,
    inputs: u64,
    force: bool,
    usable_yt: bool,
    now: Instant,
) -> bool {
    let Some((at, attempted)) = attempt else {
        return true;
    };
    let since = now.saturating_duration_since(at);
    if inputs != attempted || force {
        since >= FORCE_GAP
    } else {
        since >= holodex_every(usable_yt)
    }
}

fn leased(until: Option<Instant>, now: Instant) -> bool {
    until.is_some_and(|until| now < until)
}

fn rebuild_due(woken: bool, holodex_due: bool, built_at: Option<Instant>, now: Instant) -> bool {
    woken
        || holodex_due
        || built_at.is_none_or(|at| now.saturating_duration_since(at) >= KEEP_WANTED)
}

/// Stores `next` and says whether it differs from what was there.
fn replace_if_changed(slot: &mut Option<Vec<StreamListFacts>>, next: Vec<StreamListFacts>) -> bool {
    if slot.as_ref() == Some(&next) {
        return false;
    }
    *slot = Some(next);
    true
}

fn holodex_key(cfg: &Config) -> Option<String> {
    cfg.holodex_api_key
        .clone()
        .filter(|key| !key.trim().is_empty())
}

fn holodex_jwt(cfg: &Config) -> Option<String> {
    cfg.holodex_jwt.clone().filter(|jwt| !jwt.is_empty())
}

/// What a Holodex fetch for the list depends on, hashed; `None` when the list
/// cannot fetch at all. Never logged: the favorites hash covers the JWT.
fn holodex_inputs(kind: ListKind, cfg: &Config, roster: &[String]) -> Option<u64> {
    let key = holodex_key(cfg)?;
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    let mut roster: Vec<_> = roster.iter().collect();
    roster.sort_unstable();
    roster.hash(&mut hasher);
    if kind == ListKind::Favorites {
        holodex_jwt(cfg)?.hash(&mut hasher);
    }
    Some(hasher.finish())
}

fn note_failure(state: &mut ListState, message: String) {
    if state.failing {
        tracing::debug!("Holodex 列表刷新失败，沿用上次结果：{}", message);
    } else {
        tracing::warn!("Holodex 列表刷新失败，沿用上次结果：{}", message);
    }
    state.failing = true;
    state.last_error = Some(message);
}

fn note_success(state: &mut ListState, fetch: HolodexFetch) {
    if state.failing {
        tracing::info!("Holodex 列表刷新恢复");
    }
    state.failing = false;
    state.last_error = None;
    state.holodex = Some(fetch);
    state.holodex_ok_at = Some(Instant::now());
}

/// Fetches Holodex when due, then returns its items and the channels the list
/// keeps.
async fn holodex_items(
    kind: ListKind,
    state: &mut ListState,
    cfg: &mut Config,
    force: bool,
) -> Result<(Vec<StreamItem>, HashSet<String>), String> {
    let has_yt = crate::plugins::youtube_data::youtube_configured(cfg);
    let usable_yt = crate::plugins::youtube_data::youtube_answers_available(cfg);
    let now = Instant::now();
    let roster = crate::plugins::youtube_discovery::roster_channel_ids(cfg);
    match kind {
        ListKind::Channels => {
            if roster.is_empty() {
                return Err("尚未配置 YouTube 频道".to_string());
            }
            if holodex_key(cfg).is_none() && !has_yt {
                return Err("尚未配置 Holodex API Key".to_string());
            }
        }
        ListKind::Favorites => {
            if holodex_key(cfg).is_none() {
                return Err("尚未配置 Holodex API Key".to_string());
            }
            if holodex_jwt(cfg).is_none() {
                return Err("收藏模式需要先登录 Holodex".to_string());
            }
        }
    }

    match holodex_inputs(kind, cfg, &roster) {
        Some(inputs) if holodex_due(state.attempt, inputs, force, usable_yt, now) => {
            state.attempt = Some((now, inputs));
            let fetched = match kind {
                ListKind::Channels => {
                    crate::plugins::holodex::get_holodex_streams(roster.clone(), true)
                        .await
                        .map(|items| HolodexFetch {
                            items,
                            favorites: HashSet::new(),
                        })
                        .map_err(|e| format!("从 Holodex 获取失败：{e}"))
                }
                ListKind::Favorites => fetch_favorites(cfg, &roster).await,
            };
            match fetched {
                Ok(items) => note_success(state, items),
                Err(message) => note_failure(state, message),
            }
        }
        Some(_) => {}
        None => {
            state.holodex = None;
            state.holodex_ok_at = None;
        }
    }

    if state.holodex.is_none() && (kind == ListKind::Favorites || !has_yt) {
        return Err(state
            .last_error
            .clone()
            .unwrap_or_else(|| "尚未配置 Holodex API Key".to_string()));
    }
    let (items, favorites) = state
        .holodex
        .as_ref()
        .map(|holodex| (holodex.items.clone(), holodex.favorites.clone()))
        .unwrap_or_default();
    let allowed = roster.into_iter().chain(favorites).collect();
    Ok((items, allowed))
}

async fn fetch_favorites(cfg: &mut Config, roster: &[String]) -> Result<HolodexFetch, String> {
    let key = holodex_key(cfg).unwrap_or_default();
    let (jwt, _) = crate::plugins::holodex_account::apply_holodex_jwt_sync(cfg)
        .await
        .map_err(|e| format!("Failed to refresh Holodex JWT: {e}"))?;
    let (favorites, items) =
        crate::plugins::holodex::get_holodex_streams_with_favorites(&key, &jwt, roster)
            .await
            .map_err(|e| format!("Failed to fetch Holodex favorites: {e}"))?;
    Ok(HolodexFetch { items, favorites })
}

/// Rebuilds the list and publishes `events::HOLODEX` when the panel's content
/// changed.
async fn build(kind: ListKind, force: bool) -> Result<Arc<StreamListSnapshot>, String> {
    let list = list(kind);
    let mut state = list.state.lock().await;
    let mut cfg = load_config()
        .await
        .map_err(|e| format!("Failed to load config: {e}"))?;
    let (items, allowed) = match holodex_items(kind, &mut state, &mut cfg, force).await {
        Ok(found) => found,
        Err(message) => {
            list.set_snapshot(None);
            state.published = None;
            return Err(message);
        }
    };
    let items = crate::plugins::youtube_discovery::merge_discovered(items);
    let items = crate::plugins::youtube_data::apply_youtube_overlay(items).await;
    let items = crate::plugins::twitch_live::overlay(items);
    let items = crate::plugins::niconico_live::overlay(items);
    let mut items = filter_streams(items, allowed);
    let photos = crate::plugins::youtube_avatars::photos();
    crate::plugins::youtube_avatars::fill_missing_photos(&mut items, &photos);

    let panel = list_content(&items);
    if replace_if_changed(&mut state.published, panel) {
        events::publish(events::HOLODEX);
    }
    state.built_at = Some(Instant::now());
    let usable_yt = crate::plugins::youtube_data::youtube_answers_available(&cfg);
    let snapshot = Arc::new(StreamListSnapshot {
        items,
        holodex_ok_at: state.holodex_ok_at,
        holodex_every: holodex_every(usable_yt),
    });
    list.set_snapshot(Some(snapshot.clone()));
    Ok(snapshot)
}

/// Extends the list's lease and returns its items. `force` fetches Holodex now
/// (at most once per `FORCE_GAP`); an idle or empty list is built first.
pub(crate) async fn current(
    kind: ListKind,
    force: bool,
) -> Result<Arc<StreamListSnapshot>, String> {
    let list = list(kind);
    let was_leased = list.extend_lease(Instant::now());
    if !was_leased {
        crate::plugins::twitch_live::wake();
        crate::plugins::niconico_live::wake();
    }
    if !force && was_leased {
        if let Some(snapshot) = list.snapshot() {
            return Ok(snapshot);
        }
    }
    build(kind, force).await
}

/// Returns the video ID from the already-built 直播与预告 snapshot, without
/// extending its lease or triggering a fetch. The caller must confirm it with
/// yt-dlp before treating it as playable.
pub(crate) fn cached_live_youtube_video_id(channel_id: &str) -> Option<String> {
    [ListKind::Channels, ListKind::Favorites]
        .into_iter()
        .find_map(|kind| {
            let snapshot = list(kind).snapshot()?;
            live_youtube_video_id(channel_id, &snapshot.items)
        })
}

fn live_youtube_video_id(channel_id: &str, items: &[StreamItem]) -> Option<String> {
    let streams: Vec<_> = items
        .iter()
        .filter(|stream| {
            stream.channel.id == channel_id
                && stream.status == "live"
                && stream.stream_type != "placeholder"
                && crate::plugins::youtube::YoutubeTarget::new(channel_id, Some(&stream.id)).is_ok()
        })
        .cloned()
        .collect();
    crate::plugins::youtube::select_holodex_channel_status(channel_id, &streams).video_id
}

/// An input changed: rebuild the leased lists shortly.
pub(crate) fn wake() {
    WAKE.notify_one();
}

/// Whether either list is still within its lease; Twitch GQL and Niconico
/// listing pages poll the roster only while someone is reading a list.
pub(crate) fn any_leased() -> bool {
    let now = Instant::now();
    leased(CHANNELS.lease(), now) || leased(FAVORITES.lease(), now)
}

/// Forgets an idle list, so no Holodex call or rebuild runs for it.
fn go_idle(list: &List) {
    if let Ok(mut state) = list.state.try_lock() {
        if state.built_at.is_some() || state.holodex.is_some() {
            *state = ListState::default();
            list.set_snapshot(None);
        }
    }
}

async fn worker_pass(woken: bool) {
    let cfg = match load_config().await.map_err(|e| e.to_string()) {
        Ok(cfg) => cfg,
        Err(e) => {
            tracing::debug!("Holodex 列表读取配置失败：{}", e);
            return;
        }
    };
    let usable_yt = crate::plugins::youtube_data::youtube_answers_available(&cfg);
    let mut roster = None;
    for kind in [ListKind::Channels, ListKind::Favorites] {
        let list = list(kind);
        let now = Instant::now();
        if !leased(list.lease(), now) {
            go_idle(list);
            continue;
        }
        let channels = roster
            .get_or_insert_with(|| crate::plugins::youtube_discovery::roster_channel_ids(&cfg));
        let inputs = holodex_inputs(kind, &cfg, channels);
        let (attempt, built_at) = {
            let state = list.state.lock().await;
            (state.attempt, state.built_at)
        };
        let fetch_due =
            inputs.is_some_and(|inputs| holodex_due(attempt, inputs, false, usable_yt, now));
        if rebuild_due(woken, fetch_due, built_at, now) {
            if let Err(e) = build(kind, false).await {
                tracing::debug!("Holodex 列表 {} 重建失败：{}", kind.source(), e);
            }
        }
    }
}

static LIST_WORKER_STARTED: AtomicBool = AtomicBool::new(false);

pub struct StreamListWorker(tokio::task::JoinHandle<()>);

impl Drop for StreamListWorker {
    fn drop(&mut self) {
        self.0.abort();
        LIST_WORKER_STARTED.store(false, Ordering::SeqCst);
    }
}

pub fn start_stream_list_worker() -> Option<StreamListWorker> {
    if LIST_WORKER_STARTED.swap(true, Ordering::SeqCst) {
        return None;
    }
    Some(StreamListWorker(tokio::spawn(async {
        loop {
            let woken = tokio::select! {
                _ = WAKE.notified() => true,
                _ = tokio::time::sleep(TICK) => false,
            };
            if woken {
                // Later wake-ups in the window share this pass.
                tokio::time::sleep(DEBOUNCE).await;
            }
            worker_pass(woken).await;
        }
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream_item(
        id: &str,
        channel_id: &str,
        status: &str,
        stream_type: &str,
        start_actual: Option<&str>,
    ) -> StreamItem {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "title": id,
            "type": stream_type,
            "status": status,
            "start_actual": start_actual,
            "channel": {"id": channel_id}
        }))
        .unwrap()
    }

    fn snapshot(items: Vec<StreamItem>) -> Arc<StreamListSnapshot> {
        Arc::new(StreamListSnapshot {
            items,
            holodex_ok_at: None,
            holodex_every: HOLODEX_EVERY,
        })
    }

    #[test]
    fn priority_switch_reuses_cached_live_video_from_list_snapshot() {
        const CHILD: &str = "BILISTREAM_PRIORITY_VIDEO_CACHE_TEST";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "webui::stream_list::tests::priority_switch_reuses_cached_live_video_from_list_snapshot",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        CHANNELS.set_snapshot(Some(snapshot(vec![
            stream_item("Placehold01", "UCexample", "live", "placeholder", None),
            stream_item("bad", "UCexample", "live", "stream", None),
            stream_item("OtherVid001", "UCother", "live", "stream", None),
            stream_item(
                "ChannelVid1",
                "UCexample",
                "live",
                "stream",
                Some("2026-12-12T10:00:00Z"),
            ),
            stream_item(
                "ChannelVid2",
                "UCexample",
                "live",
                "stream",
                Some("2026-12-12T09:00:00Z"),
            ),
            stream_item("UpcomingVid", "UCexample", "upcoming", "stream", None),
        ])));
        FAVORITES.set_snapshot(Some(snapshot(vec![stream_item(
            "FavVideo001",
            "UCexample",
            "live",
            "stream",
            None,
        )])));

        assert_eq!(
            cached_live_youtube_video_id("UCexample").as_deref(),
            Some("ChannelVid2")
        );
        assert_eq!(CHANNELS.lease(), None);
        assert_eq!(FAVORITES.lease(), None);

        CHANNELS.set_snapshot(Some(snapshot(vec![stream_item(
            "UpcomingVid",
            "UCexample",
            "upcoming",
            "stream",
            None,
        )])));
        assert_eq!(
            cached_live_youtube_video_id("UCexample").as_deref(),
            Some("FavVideo001")
        );
        assert_eq!(CHANNELS.lease(), None);
        assert_eq!(FAVORITES.lease(), None);
    }

    #[test]
    fn holodex_is_a_one_minute_backstop() {
        assert_eq!(holodex_every(true), Duration::from_secs(60));
        assert_eq!(holodex_every(false), Duration::from_secs(60));
    }

    #[test]
    fn holodex_fetches_follow_cadence_input_changes_and_the_force_gap() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        assert!(holodex_due(None, 1, false, true, t0), "first fetch");
        let tried = Some((t0, 1));
        // Cadence with and without a usable key; a failed attempt counts too.
        assert!(!holodex_due(tried, 1, false, true, t0 + s(59)));
        assert!(holodex_due(tried, 1, false, true, t0 + s(60)));
        assert!(!holodex_due(tried, 1, false, false, t0 + s(59)));
        assert!(holodex_due(tried, 1, false, false, t0 + s(60)));
        // Changed inputs and forced fetches, at most once per 10s.
        assert!(!holodex_due(tried, 2, false, true, t0 + s(9)));
        assert!(holodex_due(tried, 2, false, true, t0 + s(10)));
        assert!(!holodex_due(tried, 1, true, true, t0 + s(9)));
        assert!(holodex_due(tried, 1, true, true, t0 + s(10)));
    }

    #[test]
    fn a_list_goes_idle_ten_minutes_after_the_last_request() {
        let t0 = Instant::now();
        assert!(!leased(None, t0));
        let until = Some(t0 + LEASE);
        assert!(leased(until, t0 + Duration::from_secs(10 * 60 - 1)));
        assert!(!leased(until, t0 + Duration::from_secs(10 * 60)));
    }

    #[test]
    fn a_leased_list_rebuilds_on_wake_fetch_or_every_five_minutes() {
        let t0 = Instant::now();
        let built = Some(t0);
        assert!(rebuild_due(false, false, None, t0), "never built");
        assert!(!rebuild_due(
            false,
            false,
            built,
            t0 + Duration::from_secs(299)
        ));
        assert!(rebuild_due(false, false, built, t0 + KEEP_WANTED));
        assert!(rebuild_due(true, false, built, t0));
        assert!(rebuild_due(false, true, built, t0));
    }

    #[test]
    fn an_unchanged_rebuild_publishes_nothing() {
        let item: StreamItem = serde_json::from_value(serde_json::json!({
            "id": "a", "title": "Example", "type": "stream", "status": "live",
            "channel": { "id": "UCexample", "name": "Example" }
        }))
        .unwrap();
        let mut slot = None;
        let original = list_content(std::slice::from_ref(&item));
        assert!(replace_if_changed(&mut slot, original.clone()));
        assert!(!replace_if_changed(&mut slot, original.clone()));
        let mut changed = original.clone();
        changed[0].live_viewers = Some(42);
        assert!(replace_if_changed(&mut slot, changed));
        assert!(replace_if_changed(&mut slot, original.clone()));
        let mut changed = original.clone();
        changed[0].suggested_area_id = Some(123);
        assert!(replace_if_changed(&mut slot, changed));
        assert!(replace_if_changed(&mut slot, original.clone()));
        let mut changed = original;
        changed[0].suggested_area_name = Some("Example area".to_string());
        assert!(replace_if_changed(&mut slot, changed));
    }

    #[test]
    fn a_failed_fetch_keeps_the_last_success_time() {
        let mut state = ListState::default();
        let items = || HolodexFetch {
            items: Vec::new(),
            favorites: HashSet::new(),
        };
        note_success(&mut state, items());
        let ok_at = state.holodex_ok_at;
        assert!(ok_at.is_some());
        note_failure(&mut state, "down".to_string());
        assert_eq!(state.holodex_ok_at, ok_at);
    }

    #[test]
    fn favorites_keep_discovered_roster_streams_and_follow_roster_edits() {
        const CHILD: &str = "BILISTREAM_FAVORITES_ROSTER_TEST";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "webui::stream_list::tests::favorites_keep_discovered_roster_streams_and_follow_roster_edits", "--nocapture"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let mut cfg = crate::test_support::config("favorites-test", 0);
            cfg.youtube.channel_id.clear();
            cfg.holodex_api_key = Some("test-key".into());
            cfg.holodex_jwt = Some("test-jwt".into());
            let save_roster = |channel: &str| {
                crate::storage::write_document(
                    "channels.json",
                    &serde_json::json!({
                        "channels": [{"name":"Local", "platforms":{"youtube":channel}}]
                    }),
                )
                .unwrap();
            };
            save_roster("UClocal");
            let roster = crate::plugins::youtube_discovery::roster_channel_ids(&cfg);
            let inputs = holodex_inputs(ListKind::Favorites, &cfg, &roster).unwrap();
            let item = |id: &str, channel: &str| -> StreamItem {
                serde_json::from_value(serde_json::json!({
                    "id":id, "title":id, "type":"stream", "status":"live",
                    "channel":{"id":channel}
                }))
                .unwrap()
            };
            let mut state = ListState {
                holodex: Some(HolodexFetch {
                    items: vec![item("favorite-live", "UCfavorite")],
                    favorites: ["UCfavorite".to_string()].into(),
                }),
                attempt: Some((Instant::now(), inputs)),
                ..Default::default()
            };
            let index = crate::cluster::YtIndexPayload {
                version: "test".into(),
                videos: Default::default(),
                discovered: vec![
                    item("local-live", "UClocal"),
                    item("local-watchparty", "UClocal"),
                    item("favorite-live", "UCfavorite"),
                    item("new-live", "UCnew"),
                    item("unrelated-live", "UCunrelated"),
                ],
            };
            crate::cluster::with_yt_index_role(
                crate::cluster::YtIndexRole::Peer(Arc::new(index)),
                async {
                    let (items, allowed) =
                        holodex_items(ListKind::Favorites, &mut state, &mut cfg, false)
                            .await
                            .unwrap();
                    let items = crate::plugins::youtube_discovery::merge_discovered(items);
                    let items = filter_streams(items, allowed);
                    assert_eq!(
                        items
                            .iter()
                            .map(|item| item.id.as_str())
                            .collect::<Vec<_>>(),
                        ["favorite-live", "local-live", "local-watchparty"]
                    );

                    save_roster("UCnew");
                    let roster = crate::plugins::youtube_discovery::roster_channel_ids(&cfg);
                    let changed = holodex_inputs(ListKind::Favorites, &cfg, &roster).unwrap();
                    assert_ne!(inputs, changed);
                    assert!(!holodex_due(
                        state.attempt,
                        changed,
                        false,
                        true,
                        Instant::now()
                    ));
                    let (items, allowed) =
                        holodex_items(ListKind::Favorites, &mut state, &mut cfg, false)
                            .await
                            .unwrap();
                    let items = crate::plugins::youtube_discovery::merge_discovered(items);
                    let items = filter_streams(items, allowed);
                    assert_eq!(
                        items
                            .iter()
                            .map(|item| item.id.as_str())
                            .collect::<Vec<_>>(),
                        ["favorite-live", "new-live"]
                    );

                    let channels_inputs =
                        holodex_inputs(ListKind::Channels, &cfg, &roster).unwrap();
                    let mut channels_state = ListState {
                        holodex: Some(HolodexFetch {
                            items: Vec::new(),
                            favorites: HashSet::new(),
                        }),
                        attempt: Some((Instant::now(), channels_inputs)),
                        ..Default::default()
                    };
                    let (items, allowed) =
                        holodex_items(ListKind::Channels, &mut channels_state, &mut cfg, false)
                            .await
                            .unwrap();
                    let items = crate::plugins::youtube_discovery::merge_discovered(items);
                    let items = filter_streams(items, allowed);
                    assert_eq!(
                        items
                            .iter()
                            .map(|item| item.id.as_str())
                            .collect::<Vec<_>>(),
                        ["new-live"]
                    );
                },
            )
            .await;
        });
    }
}
