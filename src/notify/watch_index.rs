//! Index-side go-live rows for the watched roster.
//!
//! The status card only describes the channel this node relays, so a watched
//! channel that is not restreamed never reported going live. This module is the
//! facade for that unrelayed signal: it polls YouTube itself, wakes as soon as
//! the shared `videos.list` store records an actual start (the same answer the
//! Channels list overlays), and reads Twitch / Niconico live cards from the
//! status-page overlay. [`super::live::LiveWatch`] consumes the merged
//! observations.
//!
//! The notifier never waits on the network: [`WatchIndex::follow_lists`]
//! records the wanted roster from the private and group lists together (and
//! asks the existing workers to keep scanning the channels.json roster), and
//! [`WatchIndex::observations`] answers from the last YouTube snapshot plus
//! `overlay([])`. A failed YouTube poll keeps the previous rows; once they
//! are older than their freshness window they stop counting, so a dead source
//! cannot hold an episode open forever. Twitch and Niconico freshness is the
//! overlay's.

use super::config::watch_account_ident;
use super::live::{LiveObservation, ResolvedWatchChannel};
use crate::cluster::now_secs;
use crate::plugins::niconico::live_id_from_link;
use crate::plugins::twitch::channel_id_from_url;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

/// How often the roster is re-read. Holodex answers the whole roster in one
/// request, so one poll is a single cheap call.
const POLL_EVERY: Duration = Duration::from_secs(45);

/// YouTube rows this old stop counting. Silence from the index is not proof
/// that a stream ended, but it must not keep an episode open either.
const STALE_AFTER: u64 = 600;

/// Runtime ownership of the single provider poller. QQ and Bili keep separate
/// interests; neither consumer waits for the other's network or model work.
pub(crate) struct Service {
    shared: Arc<Shared>,
    task: JoinHandle<()>,
}

impl Service {
    pub(crate) fn start() -> (Self, WatchIndex, WatchIndex) {
        let shared = Arc::new(Shared::default());
        let qq = WatchIndex::handle(Arc::clone(&shared), 0);
        let bili = WatchIndex::handle(Arc::clone(&shared), 1);
        let task = tokio::spawn(poll(Arc::clone(&shared)));
        (Self { shared, task }, qq, bili)
    }

    pub(crate) fn stop(&self) {
        self.task.abort();
        self.shared.stop();
    }
}
impl Drop for Service {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Clones share one fixed consumer interest. Dropping an arbitrary reader clone
/// cannot stop discovery; the final handle releases only its own interest.
#[derive(Clone)]
pub struct WatchIndex {
    shared: Arc<Shared>,
    interest: Arc<Interest>,
}

impl Default for WatchIndex {
    fn default() -> Self {
        Self::handle(Arc::new(Shared::default()), 0)
    }
}

struct Interest {
    shared: Arc<Shared>,
    slot: usize,
}
impl Drop for Interest {
    fn drop(&mut self) {
        self.shared.follow(self.slot, Wanted::default());
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
struct Wanted {
    /// Only this list drives the poller; a change here wakes it.
    youtube: Vec<String>,
    twitch: Vec<String>,
    /// Overlay Niconico cards are keyed by YouTube channel id; recover the
    /// niconico id from the same watched channel's pairing.
    niconico: Vec<(String, String)>,
}

impl Wanted {
    fn union(interests: &[Self; 2]) -> Self {
        let mut result = Self::default();
        for interest in interests {
            result.youtube.extend_from_slice(&interest.youtube);
            result.twitch.extend_from_slice(&interest.twitch);
            result.niconico.extend_from_slice(&interest.niconico);
        }
        result.youtube.sort();
        result.youtube.dedup();
        result.twitch.sort();
        result.twitch.dedup();
        result.niconico.sort();
        result.niconico.dedup();
        result
    }
}

#[derive(Default)]
struct Interests {
    slots: [Wanted; 2],
    union: Wanted,
    youtube_generation: u64,
    closed: bool,
}

#[derive(Default)]
struct Snapshot {
    /// Positive index updates only refresh the rows they actually returned.
    rows: Vec<(u64, LiveObservation)>,
    /// A complete poll answers exactly its captured roster. Adding a new
    /// interest cannot turn an older snapshot's omissions into offline proof.
    answered: HashMap<String, u64>,
}

#[derive(Default)]
struct Shared {
    wanted: Mutex<Interests>,
    snapshot: Mutex<Snapshot>,
    wake: Notify,
}

impl Shared {
    #[cfg(test)]
    fn wanted(&self) -> Wanted {
        lock_or_recover(&self.wanted, "notify watch roster")
            .union
            .clone()
    }

    fn interest(&self, slot: usize) -> Wanted {
        let held = lock_or_recover(&self.wanted, "notify watch roster");
        held.slots[slot].clone()
    }

    fn follow(&self, slot: usize, wanted: Wanted) {
        let mut held = lock_or_recover(&self.wanted, "notify watch roster");
        if held.closed || held.slots[slot] == wanted {
            return;
        }
        held.slots[slot] = wanted;
        let union = Wanted::union(&held.slots);
        if held.union == union {
            return;
        }
        let youtube_changed = held.union.youtube != union.youtube;
        if youtube_changed {
            held.youtube_generation = held.youtube_generation.wrapping_add(1);
            let mut snapshot = lock_or_recover(&self.snapshot, "notify watch snapshot");
            snapshot
                .rows
                .retain(|(_, row)| union.youtube.contains(&row.channel_id));
            snapshot.answered.retain(|id, _| union.youtube.contains(id));
        }
        crate::plugins::twitch_live::keep_roster(!union.twitch.is_empty());
        crate::plugins::niconico_live::keep_roster(!union.niconico.is_empty());
        held.union = union;
        if youtube_changed {
            self.wake.notify_one();
        }
    }

    fn stop(&self) {
        let mut held = lock_or_recover(&self.wanted, "notify watch roster");
        if held.closed {
            return;
        }
        held.closed = true;
        held.slots = Default::default();
        held.union = Default::default();
        *lock_or_recover(&self.snapshot, "notify watch snapshot") = Snapshot::default();
        crate::plugins::twitch_live::keep_roster(false);
        crate::plugins::niconico_live::keep_roster(false);
    }

    fn query(&self) -> (Vec<String>, u64) {
        let held = lock_or_recover(&self.wanted, "notify watch roster");
        (held.union.youtube.clone(), held.youtube_generation)
    }

    /// Publication checks the queried roster under the same lock as following.
    /// An index wake is positive evidence only, never a full offline inventory.
    fn publish(
        &self,
        at: u64,
        wanted: &[String],
        generation: u64,
        rows: Vec<LiveObservation>,
        complete: bool,
    ) -> bool {
        let held = lock_or_recover(&self.wanted, "notify watch roster");
        if held.closed || held.youtube_generation != generation || held.union.youtube != wanted {
            return false;
        }
        let mut snapshot = lock_or_recover(&self.snapshot, "notify watch snapshot");
        let before: Vec<_> = snapshot.rows.iter().map(|(_, row)| row.clone()).collect();
        if complete {
            snapshot.rows.clear();
            snapshot.answered = wanted.iter().map(|id| (id.clone(), at)).collect();
        }
        for row in rows
            .into_iter()
            .filter(|row| wanted.contains(&row.channel_id))
        {
            if let Some((checked_at, previous)) = snapshot
                .rows
                .iter_mut()
                .find(|(_, previous)| previous.channel_id == row.channel_id)
            {
                if at.saturating_sub(*checked_at) > STALE_AFTER
                    || row.started_at() >= previous.started_at()
                {
                    *checked_at = at;
                    *previous = row;
                }
            } else {
                snapshot.rows.push((at, row));
            }
        }
        snapshot
            .rows
            .sort_by(|(_, a), (_, b)| a.channel_id.cmp(&b.channel_id));
        !before.iter().eq(snapshot.rows.iter().map(|(_, row)| row))
    }
}

/// Recover a poisoned lock instead of substituting an empty value.
///
/// A poisoned roster used to read as "nothing is watched" (the poller stops
/// for the worker's lifetime) and a poisoned snapshot as "nothing is live" (a
/// fabricated offline edge). `error-handling.md` requires `into_inner()` plus
/// a warning for these process-wide maps.
fn lock_or_recover<'a, T>(lock: &'a Mutex<T>, name: &str) -> std::sync::MutexGuard<'a, T> {
    lock.lock().unwrap_or_else(|poisoned| {
        tracing::warn!("检测到 Poisoned 锁，已强制恢复 ({name})");
        poisoned.into_inner()
    })
}

impl WatchIndex {
    fn handle(shared: Arc<Shared>, slot: usize) -> Self {
        Self {
            interest: Arc::new(Interest {
                shared: Arc::clone(&shared),
                slot,
            }),
            shared,
        }
    }

    /// Follow the private and/or group lists through one poller.
    ///
    /// The two configs are independent, so a channel that is only on the
    /// group list still has to produce index rows. Passing `None` for both
    /// (or a non-sender) clears the YouTube snapshot and turns `keep_roster`
    /// off, same as [`Self::follow`]`(false, &[])`.
    pub fn follow_lists(
        &mut self,
        watch: Option<&[ResolvedWatchChannel]>,
        group: Option<&[ResolvedWatchChannel]>,
    ) {
        match (watch, group) {
            (None, None) => self.follow(false, &[]),
            (Some(watch), None) => self.follow(true, watch),
            (None, Some(group)) => self.follow(true, group),
            (Some(watch), Some(group)) => {
                if group.is_empty() {
                    self.follow(true, watch);
                    return;
                }
                if watch.is_empty() {
                    self.follow(true, group);
                    return;
                }
                let mut roster = Vec::with_capacity(watch.len() + group.len());
                roster.extend_from_slice(watch);
                roster.extend_from_slice(group);
                self.follow(true, &roster);
            }
        }
    }

    /// Follow this roster. Twitch/Niconico keep the status-page roster poll
    /// running even with no list lease. Only a changed YouTube set wakes this
    /// poller; an empty YouTube roster also clears that snapshot.
    pub fn follow(&mut self, active: bool, watched: &[ResolvedWatchChannel]) {
        let wanted = if active {
            Wanted {
                youtube: account_ids(watched, "youtube"),
                twitch: account_ids(watched, "twitch"),
                niconico: niconico_pairs(watched),
            }
        } else {
            Wanted::default()
        };
        self.shared.follow(self.interest.slot, wanted);
    }

    /// Rows to treat as live now. YouTube comes from the last poll; Twitch
    /// and Niconico come from the status-page overlay. Empty until a source
    /// has answered, and once that source is too old.
    ///
    /// `now` is the caller's wall clock (ledger seconds) and only ages the
    /// YouTube snapshot; overlay freshness is `Instant`-based inside the
    /// plugins, so the two sources are aged by their own clocks.
    pub fn observations(&self, now: u64) -> Vec<LiveObservation> {
        let wanted = self.shared.interest(self.interest.slot);
        let mut rows = lock_or_recover(&self.shared.snapshot, "notify watch snapshot")
            .rows
            .iter()
            .filter(|(at, row)| {
                now.saturating_sub(*at) <= STALE_AFTER && wanted.youtube.contains(&row.channel_id)
            })
            .map(|(_, row)| row.clone())
            .collect::<Vec<_>>();
        rows.extend(twitch_overlay_rows(&wanted.twitch));
        rows.extend(niconico_overlay_rows(&wanted.niconico));
        rows
    }

    /// Accounts the sources *answered* "not live" for, with the wall clock of
    /// that answer. `live` is what [`Self::observations`] (plus the status
    /// card) says is live now; an account that is neither live nor listed here
    /// is unknown — no answer yet, a stale answer or a failed poll — and
    /// unknown is never offline, so it cannot end an episode.
    pub fn silent(&self, now: u64, live: &[LiveObservation]) -> HashMap<String, u64> {
        let wanted = self.shared.interest(self.interest.slot);
        let mut silent = HashMap::new();
        // Compare through the ident so a status card's `SomeLogin` matches the
        // roster's `somelogin`, exactly as the ledger does.
        let live: HashSet<String> = live.iter().map(LiveObservation::ident).collect();
        let answered =
            |platform: &str, id: &str| !live.contains(&watch_account_ident(platform, id));
        {
            let snapshot = lock_or_recover(&self.shared.snapshot, "notify watch snapshot");
            for id in &wanted.youtube {
                if let Some(at) = snapshot
                    .answered
                    .get(id)
                    .filter(|at| now.saturating_sub(**at) <= STALE_AFTER)
                {
                    if answered("youtube", id) {
                        silent.insert(watch_account_ident("youtube", id), *at);
                    }
                }
            }
        }
        for login in &wanted.twitch {
            if answered("twitch", login) {
                if let Some(at) = crate::plugins::twitch_live::offline_at(login) {
                    let at = now.saturating_sub(at.elapsed().as_secs());
                    silent.insert(watch_account_ident("twitch", login), at);
                }
            }
        }
        for (_, niconico) in &wanted.niconico {
            if answered("niconico", niconico) {
                if let Some(at) = crate::plugins::niconico_live::offline_at(niconico) {
                    let at = now.saturating_sub(at.elapsed().as_secs());
                    silent.insert(watch_account_ident("niconico", niconico), at);
                }
            }
        }
        silent
    }

    /// Test seam: publish rows the poller would have produced.
    #[cfg(test)]
    pub(crate) fn publish_rows(&self, at: u64, rows: Vec<LiveObservation>) {
        let (wanted, generation) = self.shared.query();
        self.shared.publish(at, &wanted, generation, rows, true);
    }
}

fn account_ids(watched: &[ResolvedWatchChannel], platform: &str) -> Vec<String> {
    let mut ids: Vec<String> = watched
        .iter()
        .flat_map(|channel| channel.accounts.iter())
        .filter(|(name, _)| *name == platform)
        .map(|(_, id)| match platform {
            "twitch" => id.trim().to_ascii_lowercase(),
            _ => id.trim().to_string(),
        })
        .filter(|id| !id.is_empty())
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

fn niconico_pairs(watched: &[ResolvedWatchChannel]) -> Vec<(String, String)> {
    let mut pairs: Vec<(String, String)> = watched
        .iter()
        .filter_map(|channel| {
            let youtube = channel
                .accounts
                .iter()
                .find(|(platform, _)| *platform == "youtube")
                .map(|(_, id)| id.trim().to_string())
                .filter(|id| !id.is_empty())?;
            let niconico = channel
                .accounts
                .iter()
                .find(|(platform, _)| *platform == "niconico")
                .map(|(_, id)| crate::plugins::niconico::normalize_channel_id(id))
                .filter(|id| !id.is_empty())?;
            Some((youtube, niconico))
        })
        .collect();
    pairs.sort();
    pairs.dedup();
    pairs
}

async fn poll(shared: Arc<Shared>) {
    loop {
        let from_index = crate::plugins::youtube::take_index_live();
        poll_once(&shared, from_index).await;
        // A roster change or a store go-live wakes a sleeping poller; an
        // empty roster costs one no-op wakeup per interval.
        tokio::select! {
            _ = tokio::time::sleep(POLL_EVERY) => {}
            _ = shared.wake.notified() => {}
            _ = crate::plugins::youtube::wait_index_live() => {}
        }
    }
}

async fn poll_once(shared: &Shared, from_index: bool) {
    let (wanted, generation) = shared.query();
    if wanted.is_empty() {
        return;
    }
    let result = if from_index {
        Ok(crate::plugins::youtube::watch_live_from_index(&wanted))
    } else {
        crate::plugins::youtube::watch_live_rows(&wanted).await
    };
    match result {
        Ok(rows) => {
            if from_index && rows.is_empty() {
                // The store has no live row for this roster. That is not an
                // offline answer: a Holodex poll still owns silence.
                return;
            }
            let now = now_secs();
            let rows = rows
                .into_iter()
                .filter_map(|item| observation(item, now))
                .collect();
            if shared.publish(now, &wanted, generation, rows, !from_index) {
                crate::notify::watch_rows_changed();
            }
        }
        Err(error) => tracing::debug!("QQ 关注频道开播信号获取失败：{error}"),
    }
}

fn observation(item: crate::plugins::stream_item::StreamItem, now: u64) -> Option<LiveObservation> {
    let channel_id = item.channel.id.trim().to_string();
    if channel_id.is_empty() || item.status != "live" || item.stream_type == "placeholder" {
        return None;
    }
    // Holodex marks a scheduled stream `live` when the clock hits the
    // planned start. YouTube `actualStartTime` is the real go-live; without
    // it this is not an opening, so the later actual start stays one notice.
    let start_actual = super::live::actual_start(&item.start_actual)?;
    if super::format::unix_secs_from_rfc3339(&start_actual)? > now {
        return None;
    }
    Some(LiveObservation {
        platform: "youtube".to_string(),
        channel_id,
        channel_name: item.channel.name.trim().to_string(),
        title: Some(item.title.trim().to_string()).filter(|title| !title.is_empty()),
        thumbnail: youtube_cover(&item),
        start_actual: Some(start_actual),
        is_premiere: item.is_premiere,
    })
}

fn youtube_cover(item: &crate::plugins::stream_item::StreamItem) -> Option<String> {
    crate::plugins::stream_thumbnail_url(
        "YT",
        item.channel.id.trim(),
        Some(item.id.trim()).filter(|id| !id.is_empty()),
        item.thumbnail.as_deref(),
    )
    .filter(|url| super::format::is_public_image_url(url))
}

fn twitch_overlay_rows(logins: &[String]) -> Vec<LiveObservation> {
    if logins.is_empty() {
        return Vec::new();
    }
    crate::plugins::twitch_live::overlay(Vec::new())
        .into_iter()
        .filter(|item| item.status == "live")
        .filter_map(|item| {
            let login = channel_id_from_url(item.link.as_deref()?)?;
            if !logins.iter().any(|wanted| wanted == &login) {
                return None;
            }
            Some(LiveObservation {
                platform: "twitch".to_string(),
                channel_id: login,
                channel_name: item.channel.name.trim().to_string(),
                title: Some(item.title.trim().to_string()).filter(|title| !title.is_empty()),
                thumbnail: item.thumbnail.filter(|url| !url.trim().is_empty()),
                start_actual: super::live::actual_start(&item.start_actual),
                is_premiere: false,
            })
        })
        .collect()
}

fn niconico_overlay_rows(pairs: &[(String, String)]) -> Vec<LiveObservation> {
    if pairs.is_empty() {
        return Vec::new();
    }
    crate::plugins::niconico_live::overlay(Vec::new())
        .into_iter()
        .filter(|item| item.status == "live")
        .filter_map(|item| {
            // The live id is not needed (the card is keyed by the channel's
            // YouTube id), but a card without a parsable Niconico live link is
            // not a live program and must not become a row.
            live_id_from_link(item.link.as_deref().unwrap_or(""))?;
            let niconico = pairs
                .iter()
                .find(|(youtube, _)| youtube == &item.channel.id)
                .map(|(_, niconico)| niconico.clone())?;
            Some(LiveObservation {
                platform: "niconico".to_string(),
                channel_id: niconico,
                channel_name: item.channel.name.trim().to_string(),
                title: Some(item.title.trim().to_string()).filter(|title| !title.is_empty()),
                thumbnail: item.thumbnail.filter(|url| !url.trim().is_empty()),
                start_actual: super::live::actual_start(&item.start_actual),
                is_premiere: false,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn isolate() -> (
        crate::plugins::twitch_live::WatchTestGuard,
        crate::plugins::niconico_live::WatchTestGuard,
    ) {
        (
            crate::plugins::twitch_live::WatchTestGuard::acquire(),
            crate::plugins::niconico_live::WatchTestGuard::acquire(),
        )
    }

    fn watched(accounts: &[(&'static str, &str)]) -> Vec<ResolvedWatchChannel> {
        vec![ResolvedWatchChannel {
            kind: "configured",
            name: "主频道".into(),
            accounts: accounts
                .iter()
                .map(|(platform, id)| (*platform, (*id).to_string()))
                .collect(),
        }]
    }

    fn row(channel_id: &str) -> LiveObservation {
        LiveObservation {
            platform: "youtube".into(),
            channel_id: channel_id.into(),
            channel_name: "被关注的频道".into(),
            title: Some("【歌枠】".into()),
            thumbnail: None,
            start_actual: None,
            is_premiere: false,
        }
    }

    fn holodex_item(
        video_id: &str,
        thumbnail: Option<&str>,
    ) -> crate::plugins::stream_item::StreamItem {
        crate::plugins::stream_item::StreamItem {
            id: video_id.into(),
            title: "【VALORANT】".into(),
            stream_type: "live".into(),
            topic_id: None,
            published_at: None,
            available_at: None,
            status: "live".into(),
            start_scheduled: None,
            start_actual: Some("2026-10-26T13:05:00Z".into()),
            live_viewers: None,
            channel: crate::plugins::stream_item::StreamChannel {
                id: "UCa".into(),
                name: "兎咲ミミ".into(),
                photo: None,
            },
            link: None,
            thumbnail: thumbnail.map(str::to_string),
            placeholder_type: None,
            yt_confirmed: false,
            is_premiere: false,
        }
    }

    #[tokio::test]
    async fn an_index_go_live_publishes_without_waiting_for_holodex() {
        let _lock = isolate();
        let _ = crate::plugins::youtube::take_index_live();
        let channel = "UCwatchPollOnce01";
        let id = "watchPollOnceVid1";
        let asked = [id.to_string()];
        crate::plugins::youtube_index::record_for_test(
            &asked,
            vec![crate::plugins::youtube_data::YtVideo {
                id: id.to_string(),
                snippet: crate::plugins::youtube_data::YtSnippet {
                    title: "歌枠".to_string(),
                    channel_id: channel.to_string(),
                },
                live_streaming_details: Some(crate::plugins::youtube_data::YtLiveDetails {
                    actual_start_time: Some("2026-10-26T13:05:00Z".to_string()),
                    ..Default::default()
                }),
                content_details: None,
            }],
        );
        let mut live = WatchIndex::default();
        live.follow(true, &watched(&[("youtube", channel)]));
        poll_once(&live.shared, true).await;
        let rows = live.observations(now_secs());
        assert_eq!(rows.len(), 1, "the store live is the opening");
        assert_eq!(rows[0].channel_id, channel);
        assert_eq!(
            rows[0].start_actual.as_deref(),
            Some("2026-10-26T13:05:00Z")
        );
        crate::plugins::youtube_index::clear();
        let _ = crate::plugins::youtube::take_index_live();
    }

    #[tokio::test]
    async fn an_empty_index_wake_is_not_an_offline_answer() {
        let _lock = isolate();
        let mut live = WatchIndex::default();
        live.follow(true, &watched(&[("youtube", "UCemptyIndexWake01")]));
        live.publish_rows(100, vec![row("UCemptyIndexWake01")]);
        poll_once(&live.shared, true).await;
        assert_eq!(
            live.observations(100),
            vec![row("UCemptyIndexWake01")],
            "silence from the store must not wipe a Holodex snapshot"
        );
    }

    #[test]
    fn only_an_actual_youtube_opening_enters_the_watch_index() {
        let now = 1_000;
        let mut item = holodex_item("fixture0001", None);
        for value in [None, Some(""), Some("broken"), Some("1970-01-01T00:16:41Z")] {
            item.start_actual = value.map(str::to_owned);
            assert!(observation(item.clone(), now).is_none());
        }
        item.start_actual = Some("1970-01-01T08:16:40+08:00".into());
        let started = observation(item.clone(), now).expect("actual start");
        assert_eq!(started.started_at(), Some(now));
        item.status = "upcoming".into();
        assert!(observation(item.clone(), now).is_none());
        item.status = "live".into();
        item.stream_type = "placeholder".into();
        assert!(observation(item, now).is_none());
    }

    #[test]
    fn youtube_poller_rows_carry_the_cdn_cover() {
        let from_id = observation(holodex_item("fixture0001", None), u64::MAX).expect("row");
        assert_eq!(
            from_id.thumbnail.as_deref(),
            Some("https://i.ytimg.com/vi/fixture0001/sddefault.jpg")
        );
        let listed = "https://i.ytimg.com/vi/fixture0001/maxresdefault.jpg";
        let from_list =
            observation(holodex_item("fixture0001", Some(listed)), u64::MAX).expect("row");
        assert_eq!(from_list.thumbnail.as_deref(), Some(listed));
    }

    #[test]
    fn all_three_platforms_keep_the_status_page_roster_and_the_youtube_poller_keeps_only_youtube_ids(
    ) {
        let _lock = isolate();
        let mut live = WatchIndex::default();
        live.follow(
            true,
            &watched(&[
                ("youtube", "UCa"),
                ("twitch", "LOGIN"),
                ("niconico", "vspo"),
                ("youtube", "UCa"),
            ]),
        );
        assert_eq!(live.shared.wanted().youtube, vec!["UCa".to_string()]);
        assert_eq!(live.shared.wanted().twitch, vec!["login".to_string()]);
        assert_eq!(
            live.shared.wanted().niconico,
            vec![("UCa".to_string(), "vspo".to_string())]
        );
        assert!(crate::plugins::twitch_live::roster_kept());
        assert!(crate::plugins::niconico_live::roster_kept());
        live.publish_rows(100, vec![row("UCa")]);
        assert_eq!(live.observations(100), vec![row("UCa")]);

        // The watch list turning off must not keep the last rows alive.
        live.follow(false, &[]);
        assert!(live.shared.wanted().youtube.is_empty());
        assert!(!crate::plugins::twitch_live::roster_kept());
        assert!(!crate::plugins::niconico_live::roster_kept());
        assert!(live.observations(100).is_empty());
    }

    #[test]
    fn silent_names_only_accounts_a_source_answered_not_live_for() {
        let _lock = isolate();
        let mut live = WatchIndex::default();
        live.follow(
            true,
            &watched(&[("youtube", "UCa"), ("youtube", "UCb"), ("twitch", "LOGIN")]),
        );
        // The poll answered: `UCa` is live, `UCb` is not. Twitch has not
        // answered at all, so it is unknown rather than offline.
        live.publish_rows(1_000, vec![row("UCa")]);
        let silent = live.silent(1_010, &live.observations(1_010));
        assert_eq!(silent.get("youtube:UCb"), Some(&1_000));
        assert!(!silent.contains_key("youtube:UCa"));
        assert!(
            !silent.contains_key("twitch:login"),
            "silence is not an answer"
        );
    }

    #[test]
    fn silent_ignores_a_snapshot_older_than_its_window() {
        let _lock = isolate();
        let mut live = WatchIndex::default();
        live.follow(true, &watched(&[("youtube", "UCb")]));
        // An empty answer says `UCb` is not live...
        live.publish_rows(1_000, Vec::new());
        assert!(live
            .silent(1_000 + STALE_AFTER, &[])
            .contains_key("youtube:UCb"));
        // ...until the poll itself is older than its window: then it proves
        // nothing either way.
        assert!(live.silent(1_000 + STALE_AFTER + 1, &[]).is_empty());
    }

    #[test]
    fn silent_reads_a_fresh_twitch_or_niconico_roster_answer() {
        let _lock = isolate();
        let mut live = WatchIndex::default();
        live.follow(
            true,
            &watched(&[
                ("youtube", "UCa"),
                ("twitch", "LOGIN"),
                ("niconico", "vspo"),
            ]),
        );
        live.publish_rows(1_000, vec![row("UCa")]);
        crate::plugins::twitch_live::publish_offline(Instant::now(), &[("login", "UCa")]);
        crate::plugins::niconico_live::publish_offline(Instant::now(), &[("vspo", "UCa")]);
        let silent = live.silent(1_010, &live.observations(1_010));
        assert!(!silent.contains_key("youtube:UCa"));
        assert!(silent.contains_key("twitch:login"));
        assert!(silent.contains_key("niconico:vspo"));
    }

    #[test]
    fn another_roster_account_cannot_answer_a_watched_account_offline() {
        let _lock = isolate();
        let mut live = WatchIndex::default();
        live.follow(
            true,
            &watched(&[
                ("youtube", "UCa"),
                ("twitch", "login"),
                ("niconico", "vspo"),
            ]),
        );
        crate::plugins::twitch_live::publish_offline(Instant::now(), &[("other", "UCother")]);
        crate::plugins::niconico_live::publish_offline(Instant::now(), &[("other", "UCother")]);
        assert!(live.silent(1_000, &[]).is_empty());

        crate::plugins::twitch_live::publish_live(Instant::now(), "login", "UCa", "live", None);
        crate::plugins::niconico_live::publish_live(
            Instant::now(),
            "vspo",
            "UCa",
            "lv-watch-live-proof",
            "live",
        );
        assert!(
            live.silent(1_000, &[]).is_empty(),
            "missing display rows are not offline proof"
        );
    }

    #[test]
    fn youtube_only_watch_does_not_keep_the_twitch_or_niconico_roster() {
        let _lock = isolate();
        let mut live = WatchIndex::default();
        live.follow(true, &watched(&[("youtube", "UCa")]));
        assert!(!crate::plugins::twitch_live::roster_kept());
        assert!(!crate::plugins::niconico_live::roster_kept());
    }

    #[test]
    fn dropping_the_index_stops_keeping_the_roster() {
        let _lock = isolate();
        {
            let mut live = WatchIndex::default();
            live.follow(
                true,
                &watched(&[
                    ("youtube", "UCa"),
                    ("twitch", "urs_toko"),
                    ("niconico", "vspo"),
                ]),
            );
            assert!(crate::plugins::twitch_live::roster_kept());
            assert!(crate::plugins::niconico_live::roster_kept());
        }
        assert!(!crate::plugins::twitch_live::roster_kept());
        assert!(!crate::plugins::niconico_live::roster_kept());
    }

    #[test]
    fn rows_stop_counting_once_the_last_poll_is_stale() {
        let _lock = isolate();
        let mut live = WatchIndex::default();
        live.follow(true, &watched(&[("youtube", "UCa")]));
        live.publish_rows(1_000, vec![row("UCa")]);
        assert_eq!(live.observations(1_000 + STALE_AFTER).len(), 1);
        assert!(
            live.observations(1_000 + STALE_AFTER + 1).is_empty(),
            "a dead index must not hold an episode open"
        );
    }

    #[test]
    fn a_failed_poll_keeps_the_previous_rows() {
        let _lock = isolate();
        let mut live = WatchIndex::default();
        live.follow(true, &watched(&[("youtube", "UCa")]));
        live.publish_rows(1_000, vec![row("UCa")]);
        // No publish happened here: that is what `Err` from the fetch does.
        assert_eq!(live.observations(1_010), vec![row("UCa")]);
    }

    #[test]
    fn a_poisoned_lock_still_serves_the_last_rows() {
        let _lock = isolate();
        let mut live = WatchIndex::default();
        live.follow(true, &watched(&[("youtube", "UCa")]));
        live.publish_rows(1_000, vec![row("UCa")]);

        // Poison both maps: a panicking holder must not read as "nothing".
        let shared = Arc::clone(&live.shared);
        std::thread::spawn(move || {
            let _roster = shared.wanted.lock().unwrap();
            let _snapshot = shared.snapshot.lock().unwrap();
            panic!("poison the watch-index locks");
        })
        .join()
        .expect_err("the holder thread panics");

        assert_eq!(live.shared.wanted().youtube, vec!["UCa".to_string()]);
        assert_eq!(live.observations(1_000), vec![row("UCa")]);
    }

    #[test]
    fn twitch_and_niconico_overlay_cards_join_the_youtube_snapshot() {
        let _lock = isolate();
        let mut live = WatchIndex::default();
        live.follow(
            true,
            &watched(&[
                ("youtube", "UCa"),
                ("twitch", "urs_toko"),
                ("niconico", "watchvspo"),
            ]),
        );
        live.publish_rows(1_000, vec![row("UCa")]);
        crate::plugins::twitch_live::publish_live(
            Instant::now(),
            "urs_toko",
            "UCa",
            "宿題",
            Some("https://preview.example/t.jpg"),
        );
        crate::plugins::niconico_live::publish_live(
            Instant::now(),
            "watchvspo",
            "UCa",
            "lv-watch-9101",
            "激ロー",
        );

        let rows = live.observations(1_000);
        assert!(rows
            .iter()
            .any(|row| row.platform == "youtube" && row.channel_id == "UCa"));
        let twitch = rows
            .iter()
            .find(|row| row.platform == "twitch")
            .expect("twitch overlay card");
        assert_eq!(twitch.channel_id, "urs_toko");
        assert_eq!(twitch.title.as_deref(), Some("宿題"));
        assert_eq!(
            twitch.thumbnail.as_deref(),
            Some("https://preview.example/t.jpg")
        );
        let niconico = rows
            .iter()
            .find(|row| row.platform == "niconico")
            .expect("niconico overlay card");
        assert_eq!(niconico.channel_id, "watchvspo");
        assert_eq!(niconico.title.as_deref(), Some("激ロー"));
    }

    #[test]
    fn stale_twitch_overlay_drops_without_clearing_youtube() {
        let _lock = isolate();
        let mut live = WatchIndex::default();
        live.follow(
            true,
            &watched(&[("youtube", "UCa"), ("twitch", "urs_toko")]),
        );
        live.publish_rows(1_000, vec![row("UCa")]);
        let twitch_stale = Instant::now()
            .checked_sub(std::time::Duration::from_secs(91))
            .expect("monotonic clock has been running");
        crate::plugins::twitch_live::publish_live(twitch_stale, "urs_toko", "UCa", "宿題", None);

        assert_eq!(live.observations(1_000), vec![row("UCa")]);
    }

    #[test]
    fn an_ended_niconico_overlay_card_is_not_live() {
        let _lock = isolate();
        let mut live = WatchIndex::default();
        live.follow(
            true,
            &watched(&[("youtube", "UCa"), ("niconico", "watchvspo")]),
        );
        live.publish_rows(1_000, vec![row("UCa")]);
        crate::plugins::niconico_ended::note_ended("lv-watch-9102");
        crate::plugins::niconico_live::publish_live(
            Instant::now(),
            "watchvspo",
            "UCa",
            "lv-watch-9102",
            "激ロー",
        );
        assert_eq!(live.observations(1_000), vec![row("UCa")]);
        assert!(
            !live
                .silent(1_000, &live.observations(1_000))
                .contains_key("niconico:watchvspo"),
            "a withheld program card is not a fresh channel-wide offline answer"
        );
    }

    #[test]
    fn a_group_only_roster_is_followed_without_the_private_list() {
        let _lock = isolate();
        let mut live = WatchIndex::default();
        live.follow_lists(
            None,
            Some(&watched(&[
                ("youtube", "UCgroup"),
                ("twitch", "GROUPLOGIN"),
            ])),
        );
        assert_eq!(live.shared.wanted().youtube, vec!["UCgroup".to_string()]);
        assert_eq!(live.shared.wanted().twitch, vec!["grouplogin".to_string()]);
        assert!(crate::plugins::twitch_live::roster_kept());
        live.publish_rows(100, vec![row("UCgroup")]);
        live.follow_lists(
            None,
            Some(&watched(&[
                ("youtube", "UCgroup"),
                ("twitch", "GROUPLOGIN"),
            ])),
        );
        assert_eq!(
            live.observations(100),
            vec![row("UCgroup")],
            "a later tick must not treat the private list being off as empty"
        );
    }

    #[test]
    fn private_and_group_rosters_are_unioned_and_deduped() {
        let _lock = isolate();
        let mut live = WatchIndex::default();
        live.follow_lists(
            Some(&watched(&[("youtube", "UCprivate"), ("twitch", "priv")])),
            Some(&watched(&[
                ("youtube", "UCgroup"),
                ("youtube", "UCprivate"),
                ("twitch", "grp"),
            ])),
        );
        assert_eq!(
            live.shared.wanted().youtube,
            vec!["UCgroup".to_string(), "UCprivate".to_string()]
        );
        assert_eq!(
            live.shared.wanted().twitch,
            vec!["grp".to_string(), "priv".to_string()]
        );
        assert!(crate::plugins::twitch_live::roster_kept());
    }

    #[test]
    fn both_lists_off_clears_the_index() {
        let _lock = isolate();
        let mut live = WatchIndex::default();
        live.follow_lists(None, Some(&watched(&[("youtube", "UCgroup")])));
        live.publish_rows(100, vec![row("UCgroup")]);
        live.follow_lists(None, None);
        assert!(live.shared.wanted().youtube.is_empty());
        assert!(live.observations(100).is_empty());
        assert!(!crate::plugins::twitch_live::roster_kept());
    }

    #[tokio::test]
    async fn shared_service_keeps_independent_interests_and_clone_lifetimes() {
        let _lock = isolate();
        let (mut service, mut qq, mut bili) = Service::start();
        qq.follow_lists(
            Some(&watched(&[("youtube", "UCprivate")])),
            Some(&watched(&[("youtube", "UCgroup"), ("twitch", "group")])),
        );
        bili.follow(
            true,
            &watched(&[("youtube", "UCgroup"), ("twitch", "group")]),
        );
        assert_eq!(service.shared.wanted().youtube, ["UCgroup", "UCprivate"]);
        assert!(crate::plugins::twitch_live::roster_kept());
        qq.publish_rows(100, vec![row("UCprivate"), row("UCgroup")]);
        assert_eq!(qq.observations(100).len(), 2);
        assert_eq!(bili.observations(100), vec![row("UCgroup")]);

        let reader = bili.clone();
        drop(bili);
        assert_eq!(reader.observations(100), vec![row("UCgroup")]);
        // The supervisor keeps a reader while its Worker retires. That
        // retirement clears only QQ's interest, leaving Bili discovery alive.
        qq.follow(false, &[]);
        drop(qq);
        assert_eq!(service.shared.wanted().youtube, ["UCgroup"]);
        assert!(crate::plugins::twitch_live::roster_kept());
        drop(reader);
        assert!(service.shared.wanted().youtube.is_empty());
        assert!(!crate::plugins::twitch_live::roster_kept());
        service.stop();
        assert!((&mut service.task).await.unwrap_err().is_cancelled());
    }

    #[tokio::test]
    async fn stopped_service_cannot_be_revived_by_surviving_readers() {
        let _lock = isolate();
        let (mut service, mut qq, mut bili) = Service::start();
        let wanted = watched(&[("youtube", "UCa"), ("twitch", "login")]);
        qq.follow(true, &wanted);
        qq.publish_rows(100, vec![row("UCa")]);
        service.stop();
        bili.follow(true, &wanted);
        qq.follow(true, &wanted);
        assert!(qq.observations(100).is_empty());
        assert!(bili.observations(100).is_empty());
        assert!(service.shared.wanted().youtube.is_empty());
        assert!(!crate::plugins::twitch_live::roster_kept());
        assert!((&mut service.task).await.unwrap_err().is_cancelled());
    }

    #[test]
    fn added_interest_does_not_borrow_an_older_poll_as_offline_evidence() {
        let _lock = isolate();
        let shared = Arc::new(Shared::default());
        let mut qq = WatchIndex::handle(Arc::clone(&shared), 0);
        let mut bili = WatchIndex::handle(Arc::clone(&shared), 1);
        qq.follow(true, &watched(&[("youtube", "UCa")]));
        qq.publish_rows(100, Vec::new());
        let (old_wanted, old_generation) = shared.query();
        bili.follow(true, &watched(&[("youtube", "UCb")]));
        assert_eq!(qq.silent(100, &[]).get("youtube:UCa"), Some(&100));
        assert!(bili.silent(100, &[]).is_empty());
        assert!(!shared.publish(101, &old_wanted, old_generation, vec![row("UCa")], true));
        assert!(
            qq.observations(101).is_empty(),
            "stale roster response must not publish"
        );
        let (wanted, generation) = shared.query();
        shared.publish(102, &wanted, generation, vec![row("UCa")], true);
        assert_eq!(bili.silent(102, &[]).get("youtube:UCb"), Some(&102));
    }

    #[test]
    fn positive_index_updates_never_refresh_unanswered_or_stale_accounts() {
        let _lock = isolate();
        let mut index = WatchIndex::default();
        index.follow(true, &watched(&[("youtube", "UCa"), ("youtube", "UCb")]));
        index.publish_rows(100, vec![row("UCb")]);
        let (wanted, generation) = index.shared.query();
        index
            .shared
            .publish(800, &wanted, generation, vec![row("UCa")], false);
        assert_eq!(index.observations(800), vec![row("UCa")]);
        assert!(
            index.silent(800, &index.observations(800)).is_empty(),
            "an index update for UCa cannot renew UCb's old offline evidence"
        );

        let mut fresh = WatchIndex::default();
        fresh.follow(true, &watched(&[("youtube", "UCa"), ("youtube", "UCb")]));
        let (wanted, generation) = fresh.shared.query();
        fresh
            .shared
            .publish(900, &wanted, generation, vec![row("UCa")], false);
        assert_eq!(fresh.observations(900), vec![row("UCa")]);
        assert!(
            fresh.silent(900, &fresh.observations(900)).is_empty(),
            "positive-only snapshot has no offline inventory for UCb"
        );
    }

    #[test]
    fn overlapping_youtube_streams_choose_the_newest_start_independent_of_order() {
        let _lock = isolate();
        let channel = watched(&[("youtube", "UCa")]);
        let mut older = row("UCa");
        older.title = Some("Older video still live".into());
        older.start_actual = Some("2026-12-13T10:00:00Z".into());
        let mut newer = row("UCa");
        newer.title = Some("Newer video live".into());
        newer.start_actual = Some("2026-12-13T11:00:00Z".into());

        for rows in [
            vec![older.clone(), newer.clone()],
            vec![newer.clone(), older.clone()],
        ] {
            let mut index = WatchIndex::default();
            index.follow(true, &channel);
            index.publish_rows(100, rows);
            let observed = index.observations(100);
            assert_eq!(observed.len(), 1);
            assert_eq!(observed[0].title.as_deref(), Some("Newer video live"));
            assert_eq!(
                observed[0].start_actual.as_deref(),
                Some("2026-12-13T11:00:00Z")
            );

            let (wanted, generation) = index.shared.query();
            index
                .shared
                .publish(101, &wanted, generation, vec![older.clone()], false);
            let observed = index.observations(101);
            assert_eq!(observed.len(), 1);
            assert_eq!(observed[0].title.as_deref(), Some("Newer video live"));
        }
    }
}
