//! Index-side go-live rows for the watched roster.
//!
//! The status card only describes the channel this node relays, so a watched
//! channel that is not restreamed never reported going live. This module is the
//! facade for that unrelayed signal: it polls YouTube itself, and reads Twitch
//! / Niconico live cards from the status-page overlay. [`super::live::LiveWatch`]
//! consumes the merged observations.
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

#[derive(Default)]
pub struct WatchIndex {
    shared: Arc<Shared>,
    task: Option<JoinHandle<()>>,
}

impl Drop for WatchIndex {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
        // This is the only owner of the "scan the roster with no list lease"
        // flag. A worker teardown (or a test ending) must not leave GQL /
        // listing passes running.
        crate::plugins::twitch_live::keep_roster(false);
        crate::plugins::niconico_live::keep_roster(false);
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

#[derive(Default)]
struct Shared {
    /// Watched account ids; empty when this node does not send or the watch
    /// list is off. YouTube ids feed this poller; Twitch/Niconico only filter
    /// overlay cards.
    wanted: Mutex<Wanted>,
    /// `(read at, live rows)` of the last successful YouTube poll.
    snapshot: Mutex<Option<(u64, Vec<LiveObservation>)>>,
    /// Wakes the YouTube poller when that roster changes.
    wake: Notify,
}

impl Shared {
    fn wanted(&self) -> Wanted {
        lock_or_recover(&self.wanted, "notify watch roster").clone()
    }

    fn publish(&self, at: u64, rows: Vec<LiveObservation>) {
        *lock_or_recover(&self.snapshot, "notify watch snapshot") = Some((at, rows));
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
    /// Start the poller. Called from the worker loop, so a runtime exists;
    /// workers built without one keep an empty snapshot.
    ///
    /// A finished poller is restarted: this is called once at worker boot, so
    /// a panic inside the task would otherwise stop watched-channel 开播
    /// notices for the worker's lifetime.
    pub fn start(&mut self) {
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        if let Some(task) = self.task.as_ref() {
            if !task.is_finished() {
                return;
            }
            tracing::warn!("QQ 关注频道轮询任务已退出，重新启动");
        }
        let shared = Arc::clone(&self.shared);
        self.task = Some(tokio::spawn(poll(shared)));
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
        crate::plugins::twitch_live::keep_roster(!wanted.twitch.is_empty());
        crate::plugins::niconico_live::keep_roster(!wanted.niconico.is_empty());
        let youtube_empty = wanted.youtube.is_empty();
        let youtube_changed = {
            let mut guard = lock_or_recover(&self.shared.wanted, "notify watch roster");
            let youtube_changed = guard.youtube != wanted.youtube;
            *guard = wanted;
            youtube_changed
        };
        if !youtube_changed {
            return;
        }
        if youtube_empty {
            self.shared.publish(now_secs(), Vec::new());
        }
        self.shared.wake.notify_one();
    }

    /// Rows to treat as live now. YouTube comes from the last poll; Twitch
    /// and Niconico come from the status-page overlay. Empty until a source
    /// has answered, and once that source is too old.
    ///
    /// `now` is the caller's wall clock (ledger seconds) and only ages the
    /// YouTube snapshot; overlay freshness is `Instant`-based inside the
    /// plugins, so the two sources are aged by their own clocks.
    pub fn observations(&self, now: u64) -> Vec<LiveObservation> {
        let wanted = self.shared.wanted();
        let mut rows = lock_or_recover(&self.shared.snapshot, "notify watch snapshot")
            .as_ref()
            .filter(|(at, _)| now.saturating_sub(*at) <= STALE_AFTER)
            .map(|(_, rows)| rows.clone())
            .unwrap_or_default();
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
        let wanted = self.shared.wanted();
        let mut silent = HashMap::new();
        // Compare through the ident so a status card's `SomeLogin` matches the
        // roster's `somelogin`, exactly as the ledger does.
        let live: HashSet<String> = live.iter().map(LiveObservation::ident).collect();
        let answered =
            |platform: &str, id: &str| !live.contains(&watch_account_ident(platform, id));
        let youtube_at = lock_or_recover(&self.shared.snapshot, "notify watch snapshot")
            .as_ref()
            .filter(|(at, _)| now.saturating_sub(*at) <= STALE_AFTER)
            .map(|(at, _)| *at);
        if let Some(at) = youtube_at {
            for id in &wanted.youtube {
                if answered("youtube", id) {
                    silent.insert(watch_account_ident("youtube", id), at);
                }
            }
        }
        if let Some(at) = crate::plugins::twitch_live::roster_answered() {
            let at = now.saturating_sub(at.elapsed().as_secs());
            for login in &wanted.twitch {
                if answered("twitch", login) {
                    silent.insert(watch_account_ident("twitch", login), at);
                }
            }
        }
        if let Some(at) = crate::plugins::niconico_live::roster_answered() {
            let at = now.saturating_sub(at.elapsed().as_secs());
            for (_, niconico) in &wanted.niconico {
                if answered("niconico", niconico) {
                    silent.insert(watch_account_ident("niconico", niconico), at);
                }
            }
        }
        silent
    }

    /// Test seam: publish rows the poller would have produced.
    #[cfg(test)]
    pub(crate) fn publish_rows(&self, at: u64, rows: Vec<LiveObservation>) {
        self.shared.publish(at, rows);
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
        let wanted = shared.wanted().youtube;
        if !wanted.is_empty() {
            let result = crate::plugins::youtube::watch_live_rows(&wanted).await;
            // Drop a poll whose roster was replaced while it ran.
            if shared.wanted().youtube == wanted {
                match result {
                    Ok(rows) => {
                        let rows = rows.into_iter().filter_map(observation).collect();
                        shared.publish(now_secs(), rows);
                    }
                    Err(error) => tracing::debug!("QQ 关注频道开播信号获取失败：{error}"),
                }
            }
        }
        // A roster change wakes a sleeping poller; an empty roster costs one
        // no-op wakeup per interval.
        tokio::select! {
            _ = tokio::time::sleep(POLL_EVERY) => {}
            _ = shared.wake.notified() => {}
        }
    }
}

fn observation(item: crate::plugins::stream_item::StreamItem) -> Option<LiveObservation> {
    let channel_id = item.channel.id.trim().to_string();
    if channel_id.is_empty() {
        return None;
    }
    // Holodex marks a scheduled stream `live` when the clock hits the
    // planned start. YouTube `actualStartTime` is the real go-live; without
    // it this is not an opening, so the later actual start stays one notice.
    let start_actual = super::live::actual_start(&item.start_actual)?;
    Some(LiveObservation {
        platform: "youtube".to_string(),
        channel_id,
        channel_name: item.channel.name.trim().to_string(),
        title: Some(item.title.trim().to_string()).filter(|title| !title.is_empty()),
        thumbnail: youtube_cover(&item),
        start_actual: Some(start_actual),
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
        }
    }

    #[test]
    fn a_holodex_live_without_actual_start_is_not_a_go_live() {
        let mut premature = holodex_item("fixture0001", None);
        premature.start_actual = None;
        assert!(
            observation(premature).is_none(),
            "Holodex flipping a schedule to live is not the opening"
        );
        let started = observation(holodex_item("fixture0001", None)).expect("actual start");
        assert_eq!(
            started.start_actual.as_deref(),
            Some("2026-10-26T13:05:00Z")
        );
    }

    #[test]
    fn youtube_poller_rows_carry_the_cdn_cover() {
        let from_id = observation(holodex_item("fixture0001", None)).expect("row");
        assert_eq!(
            from_id.thumbnail.as_deref(),
            Some("https://i.ytimg.com/vi/fixture0001/sddefault.jpg")
        );
        let listed = "https://i.ytimg.com/vi/fixture0001/maxresdefault.jpg";
        let from_list = observation(holodex_item("fixture0001", Some(listed))).expect("row");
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
}
