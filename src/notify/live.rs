//! Go-live notices for the 开播通知关注列表 (watch list).
//!
//! Trigger point (documented in design §2.1): a watched channel counts as
//! live when an index row for one of its linked accounts says so. The rows
//! come from two places, both fed into [`LiveWatch::channel_live`] and
//! [`LiveWatch::group_live`]: the YouTube/Twitch/Niconico status card of this
//! node or of any fresh cluster node (only the relayed channel), and the
//! watched roster read by [`super::watch_index`] (YouTube poll plus Twitch/
//! Niconico overlay cards). The index follows the private and group lists as
//! one roster, so a channel that is only on 群开播通知关注列表 still reports
//! going live. The notice is not tied to whether the relay actually started.
//!
//! One notice per channel episode, cluster-wide. All linked platforms share
//! `stream.live:<kind>:<name>`, kept in step with a per-account mark for
//! each linked account; an open mark on any of them covers the episode.
//! Without a confirmed newer YouTube opening, closing an episode requires
//! every source to answer offline for `END_HOLD_SECS`. Silence is not an answer.
//!
//! All detection lives in [`LiveWatch::channel_live`], the single call site
//! the analytics plan will later swap for an `events::emit(ChannelLive)`.

use super::config::{watch_account_ident, WatchCatalog, WatchConfig};
use super::event::{AlertEvent, EventKind, ItemExtra, LiveInfo, Phase};
use super::ledger::NotifyLedger;
use crate::webui::state::StatusData;
use std::collections::{HashMap, HashSet};

/// How long every source must answer "not live" before the session ends.
pub const END_HOLD_SECS: u64 = 600;
const SIMULCAST_WINDOW_SECS: u64 = 90;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveObservation {
    pub platform: String,
    pub channel_id: String,
    /// Configured display name from the status card. Empty when a peer status
    /// only carried the platform id.
    pub channel_name: String,
    pub title: Option<String>,
    /// Public cover of this broadcast, straight from the platform status.
    /// Empty when the platform exposes none (Niconico today).
    pub thumbnail: Option<String>,
    /// RFC3339 `actualStartTime` when the platform has one. YouTube rows
    /// without it are Holodex's on-schedule "live" and are not a go-live.
    pub start_actual: Option<String>,
    /// YouTube Premiere. Twitch/Niconico stay false.
    pub is_premiere: bool,
}

impl LiveObservation {
    pub(super) fn started_at(&self) -> Option<u64> {
        super::format::unix_secs_from_rfc3339(self.start_actual.as_deref()?)
    }

    pub fn ident(&self) -> String {
        watch_account_ident(&self.platform, &self.channel_id)
    }

    /// A name a person can read. A raw YouTube channel id is not one.
    pub fn readable_name(&self) -> Option<String> {
        for value in [self.channel_name.trim(), self.channel_id.trim()] {
            if value.is_empty() {
                continue;
            }
            if self.platform.eq_ignore_ascii_case("youtube") && looks_like_youtube_channel_id(value)
            {
                continue;
            }
            return Some(value.to_string());
        }
        None
    }
}

pub(crate) fn actual_start(value: &Option<String>) -> Option<String> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|start| !start.is_empty())
        .map(str::to_string)
}

fn looks_like_youtube_channel_id(value: &str) -> bool {
    let compact: String = value.chars().filter(|ch| !ch.is_whitespace()).collect();
    compact.len() >= 22
        && compact.starts_with("UC")
        && compact
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

/// Live channels in one node's status.
///
/// YouTube is omitted: Holodex flips a scheduled stream to `live` at the
/// planned clock, and the status card has no `actualStartTime`. Watch-index
/// rows after `videos.list` are the YouTube go-live signal.
pub fn observations(status: &StatusData) -> Vec<LiveObservation> {
    let mut out = Vec::new();
    if let Some(tw) = status
        .twitch
        .as_ref()
        .filter(|s| s.source_state == crate::webui::state::SourceState::Live)
    {
        // Twitch hands out a grey placeholder card until the encoder has been
        // up for a while, and the notice goes out before that: a placeholder
        // cover is worse than no cover, so this platform never carries one.
        out.push((
            "twitch",
            tw.channel_id.clone(),
            tw.channel_name.clone(),
            tw.title.clone(),
            None,
        ));
    }
    if let Some(nico) = status
        .niconico
        .as_ref()
        .filter(|s| s.source_state == crate::webui::state::SourceState::Live)
    {
        out.push((
            "niconico",
            nico.channel_id.clone(),
            nico.channel_name.clone(),
            nico.title.clone(),
            nico.thumbnail.clone(),
        ));
    }
    out.into_iter()
        .filter(|(_, id, _, _, _)| !id.trim().is_empty())
        .map(|(platform, id, name, title, thumbnail)| LiveObservation {
            platform: platform.to_string(),
            channel_id: id.trim().to_string(),
            channel_name: name.trim().to_string(),
            title,
            thumbnail: thumbnail.filter(|url| !url.trim().is_empty()),
            start_actual: None,
            is_premiere: false,
        })
        .collect()
}

/// Titles a channel was last seen going live with, newest first.
///
/// Context for the one-line caption on a go-live notice: "他上次播的是 X"
/// is knowledge the model cannot get from this turn alone, and asking YouTube
/// for a channel's uploads would cost a quota unit per notice. Bounded and
/// process-local on purpose — losing it on restart only costs one blander line.
const RECENT_TITLES_MAX: usize = 200;
const RECENT_TITLES_TTL: u64 = 7 * 24 * 60 * 60;
static RECENT_TITLES: std::sync::Mutex<Vec<(String, String, u64)>> =
    std::sync::Mutex::new(Vec::new());

/// Remember what this channel went live with. A repeat of the same title is
/// not a second observation.
pub fn remember_title(key: &str, title: &str, now: u64) {
    let title = title.trim();
    if key.trim().is_empty() || title.is_empty() {
        return;
    }
    let mut guard = RECENT_TITLES.lock().unwrap_or_else(|e| e.into_inner());
    let titles = &mut *guard;
    titles.retain(|(_, _, at)| now.saturating_sub(*at) <= RECENT_TITLES_TTL);
    titles.retain(|(seen_key, seen, _)| !(seen_key == key && seen == title));
    titles.insert(0, (key.to_string(), title.to_string(), now));
    titles.truncate(RECENT_TITLES_MAX);
}

/// Up to `limit` earlier titles for this channel, newest first. The current
/// notice's own title is already in the prompt, so the caller drops it.
pub fn recent_titles(key: &str, limit: usize) -> Vec<String> {
    let guard = RECENT_TITLES.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .iter()
        .filter(|(seen_key, _, _)| seen_key == key)
        .map(|(_, title, _)| title.clone())
        .take(limit)
        .collect()
}

pub fn ledger_key(ident: &str) -> String {
    format!("{}:{}", EventKind::StreamLive.key(), ident)
}

/// A group's own episode key: `group.stream.live:<kind>:<name>:<local_id>`.
/// What one group fan-out tick produced. `resolved` means a quiet group's
/// episode mark was closed, so the ledger needs a save even when nothing is
/// sent.
pub struct GroupEvents {
    pub events: Vec<(u32, String, LiveInfo)>,
    pub resolved: bool,
}

pub fn group_live_key(channel: &ResolvedWatchChannel, local_id: u32) -> String {
    format!("group.{}:{local_id}", channel.key())
}

/// The ledger says this session was already announced and has not ended.
pub(crate) fn session_open(ledger: &NotifyLedger, key: &str) -> bool {
    open_notice_at(ledger, key).is_some()
}

fn open_notice_at(ledger: &NotifyLedger, key: &str) -> Option<u64> {
    ledger
        .mark(key)
        .filter(|mark| mark.resolved_at.is_none_or(|at| at < mark.notified_at))
        .map(|mark| mark.notified_at)
}

#[derive(Clone, Debug)]
pub struct ResolvedWatchChannel {
    pub kind: &'static str,
    pub name: String,
    pub accounts: Vec<(&'static str, String)>,
}

impl ResolvedWatchChannel {
    fn replacement_start(
        &self,
        seen: &[LiveObservation],
        notified_at: u64,
        now: u64,
    ) -> Option<u64> {
        let (_, youtube_id) = self
            .accounts
            .iter()
            .find(|(platform, _)| *platform == "youtube")?;
        let observation = seen
            .iter()
            .find(|row| row.platform == "youtube" && row.channel_id.trim() == youtube_id.trim())?;
        let start = observation.started_at()?;
        let stagger = if self.accounts.len() > 1 {
            SIMULCAST_WINDOW_SECS
        } else {
            0
        };
        (start <= now && start.saturating_sub(notified_at) > stagger).then_some(start)
    }

    fn answered_offline(&self, silent: &HashMap<String, u64>, notified_at: u64) -> bool {
        !self.accounts.is_empty()
            && self.accounts.iter().all(|(platform, id)| {
                silent
                    .get(&watch_account_ident(platform, id))
                    .is_some_and(|at| *at >= notified_at)
            })
    }

    pub fn key(&self) -> String {
        ledger_key(&format!("{}:{}", self.kind, self.name))
    }

    pub fn account_keys(&self) -> Vec<String> {
        self.accounts
            .iter()
            .map(|(p, id)| ledger_key(&watch_account_ident(p, id)))
            .collect()
    }

    pub fn episode_keys(&self) -> Vec<String> {
        std::iter::once(self.key())
            .chain(self.account_keys())
            .collect()
    }

    pub fn live_info(&self, seen: &[LiveObservation]) -> Option<LiveInfo> {
        let observed: Vec<_> = self
            .accounts
            .iter()
            .filter_map(|(platform, id)| {
                let id = id.trim();
                seen.iter().find(|observation| {
                    observation.platform == *platform
                        && if *platform == "twitch" {
                            observation.channel_id.trim().eq_ignore_ascii_case(id)
                        } else {
                            observation.channel_id.trim() == id
                        }
                })
            })
            .collect();
        if observed.is_empty() {
            return None;
        }
        Some(LiveInfo {
            platforms: observed.iter().map(|obs| obs.platform.clone()).collect(),
            name: self.name.clone(),
            title: observed
                .iter()
                .find_map(|obs| obs.title.clone().filter(|title| !title.trim().is_empty())),
            // Twitch hands out a grey placeholder card until the encoder has
            // been up for a while and the notice leaves before that, so a
            // twitch-only channel gets no cover at all rather than a grey one.
            thumbnail: observed
                .iter()
                .filter(|obs| !obs.platform.eq_ignore_ascii_case("twitch"))
                .find_map(|obs| obs.thumbnail.clone().filter(|url| !url.trim().is_empty())),
            start_actual: observed
                .iter()
                .find_map(|obs| actual_start(&obs.start_actual)),
            is_premiere: observed
                .iter()
                .any(|obs| obs.platform.eq_ignore_ascii_case("youtube") && obs.is_premiere),
            // Carry the channel mark and every per-account mark, so a renamed
            // configured subscription to the same account keeps its episode.
            episode_keys: self.episode_keys(),
        })
    }

    pub fn announced(&self, ledger: &NotifyLedger) -> bool {
        self.resolved_by_accounts(ledger).is_none()
            && self
                .episode_keys()
                .iter()
                .any(|key| session_open(ledger, key))
    }

    /// A renamed group may be absent when its episode closes. Closure of
    /// every linked account at/after that group's notification proves the
    /// obsolete group mark closed too; one closed platform is not enough.
    fn resolved_by_accounts(&self, ledger: &NotifyLedger) -> Option<u64> {
        let key = self.key();
        let group = ledger.mark(&key).filter(|_| session_open(ledger, &key))?;
        let accounts = self.account_keys();
        if accounts.is_empty() {
            return None;
        }
        accounts.iter().try_fold(0, |at, key| {
            let mark = ledger.mark(key)?;
            let resolved_at = mark.resolved_at?;
            (resolved_at >= mark.notified_at && resolved_at >= group.notified_at)
                .then_some(at.max(resolved_at))
        })
    }
}

/// Resolve configured entries at check time. Historical manual entries stay
/// stored for removal only. A later catalog edit can introduce overlap;
/// never emit twice for the same observed account.
pub fn resolve_watch(watch: &WatchConfig, catalog: &WatchCatalog) -> Vec<ResolvedWatchChannel> {
    let mut used = HashSet::new();
    watch
        .channels
        .iter()
        .filter(|entry| entry.kind() == "configured")
        .filter_map(|entry| {
            let platforms = entry.platforms(catalog)?;
            let accounts: Vec<_> = platforms
                .accounts()
                .filter(|(p, id)| used.insert(watch_account_ident(p, id)))
                .map(|(p, id)| (p, id.to_string()))
                .collect();
            (!accounts.is_empty()).then(|| ResolvedWatchChannel {
                kind: entry.kind(),
                name: entry.name().to_string(),
                accounts,
            })
        })
        .collect()
}

#[derive(Default)]
pub struct LiveWatch {
    /// Channel key → first tick every one of its accounts was *answered* "not
    /// live". Only an answer is evidence of an end: a node that has just taken
    /// over sending has asked nobody yet, and its silence is not an end.
    absent_since: HashMap<String, u64>,
}

impl LiveWatch {
    /// Feed the current observations. `silent` maps an account ident to the
    /// wall clock of the answer that said "not live"; an account missing from
    /// it is unknown, never offline. Returns the go-live events to queue (only
    /// when `can_send`) and ends sessions in the ledger (only the sender
    /// writes the ledger).
    #[allow(clippy::too_many_arguments)]
    pub fn channel_live(
        &mut self,
        now: u64,
        enabled: bool,
        watched: &[ResolvedWatchChannel],
        seen: &[LiveObservation],
        silent: &HashMap<String, u64>,
        ledger: &mut NotifyLedger,
        can_send: bool,
        already_queued: impl Fn(&str) -> bool,
    ) -> Vec<AlertEvent> {
        let mut events = Vec::new();
        for channel in watched {
            let channel_key = channel.key();
            let keys = channel.episode_keys();
            // Keep the episode's channel and per-account marks in step before
            // considering a new event: an open mark on any of them covers the
            // whole episode, and copying it across never sends a notice.
            if can_send {
                if let Some(at) = channel.resolved_by_accounts(ledger) {
                    ledger.record_resolved(&channel_key, at);
                }
            }
            let notified_at = keys
                .iter()
                .filter_map(|key| open_notice_at(ledger, key))
                .max();
            if let Some(at) = notified_at.filter(|_| can_send) {
                for key in &keys {
                    ledger.record_notified(key, at);
                }
            }
            if let Some(info) = channel.live_info(seen) {
                self.absent_since.remove(&channel_key);
                if !enabled || !can_send || keys.iter().any(|key| already_queued(key)) {
                    continue;
                }
                if let Some(at) = notified_at {
                    let Some(start) = channel.replacement_start(seen, at, now) else {
                        continue;
                    };
                    for key in &keys {
                        if session_open(ledger, key) {
                            ledger.record_resolved(key, start - 1);
                        }
                    }
                }
                events.push(
                    AlertEvent::new(EventKind::StreamLive, Phase::Fire, channel.kind, now)
                        .with_variant(&channel.name)
                        .with_extra(ItemExtra {
                            old_owner: None,
                            live: Some(info),
                        }),
                );
            } else if can_send {
                let Some(notified_at) = notified_at else {
                    self.absent_since.remove(&channel_key);
                    continue;
                };
                // An answer older than the announcement predates the stream it
                // would be closing, so it says nothing about it.
                if !channel.answered_offline(silent, notified_at) {
                    self.absent_since.remove(&channel_key);
                    continue;
                }
                let since = *self.absent_since.entry(channel_key.clone()).or_insert(now);
                if now.saturating_sub(since) < END_HOLD_SECS {
                    continue;
                }
                for key in &keys {
                    if session_open(ledger, key) {
                        ledger.record_resolved(key, now);
                    }
                }
                self.absent_since.remove(&channel_key);
            }
        }
        // A renamed or removed channel must not leave its clock behind.
        self.absent_since
            .retain(|_, at| now.saturating_sub(*at) <= END_HOLD_SECS * 6);
        events
    }

    /// Group fan-out: one episode key per (channel, group), so an announced
    /// group never suppresses the admin's private list or another group.
    /// Groups only get the opening notice; the mark closes silently. The
    /// caller records the mark only after successful delivery to that group.
    #[allow(clippy::too_many_arguments)]
    pub fn group_live(
        &mut self,
        now: u64,
        enabled: bool,
        groups: &[(u32, &str)],
        watched: &[ResolvedWatchChannel],
        seen: &[LiveObservation],
        silent: &HashMap<String, u64>,
        ledger: &mut NotifyLedger,
        can_send: bool,
    ) -> GroupEvents {
        let mut events = Vec::new();
        let mut resolved = false;
        let observations: Vec<_> = watched
            .iter()
            .map(|channel| channel.live_info(seen))
            .collect();
        for (local_id, _) in groups {
            for (channel, info) in watched.iter().zip(&observations) {
                let key = group_live_key(channel, *local_id);
                if let Some(info) = info {
                    self.absent_since.remove(&key);
                    if !enabled || !can_send {
                        continue;
                    }
                    if let Some(at) = open_notice_at(ledger, &key) {
                        let Some(start) = channel.replacement_start(seen, at, now) else {
                            continue;
                        };
                        ledger.record_resolved(&key, start - 1);
                        resolved = true;
                    }
                    events.push((*local_id, key, info.clone()));
                    continue;
                }
                if !can_send
                    || !open_notice_at(ledger, &key)
                        .is_some_and(|at| channel.answered_offline(silent, at))
                {
                    self.absent_since.remove(&key);
                    continue;
                }
                let since = *self.absent_since.entry(key.clone()).or_insert(now);
                if now.saturating_sub(since) < END_HOLD_SECS {
                    continue;
                }
                ledger.record_resolved(&key, now);
                resolved = true;
                self.absent_since.remove(&key);
            }
        }
        self.absent_since
            .retain(|_, at| now.saturating_sub(*at) <= END_HOLD_SECS * 6);
        GroupEvents { events, resolved }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::config::{WatchChannel, WatchPlatforms};

    fn watch() -> Vec<ResolvedWatchChannel> {
        named_watch("主频道")
    }

    fn named_watch(name: &str) -> Vec<ResolvedWatchChannel> {
        let mut catalog = WatchCatalog::default();
        catalog.channels.insert(
            name.to_string(),
            WatchPlatforms {
                twitch: Some("SomeLogin".into()),
                youtube: Some("UCwatched".into()),
                ..Default::default()
            },
        );
        resolve_watch(
            &WatchConfig {
                enabled: true,
                channels: vec![WatchChannel::Configured { name: name.into() }],
            },
            &catalog,
        )
    }

    /// The common test shape: watch on, sender, nothing queued.
    fn feed(
        lw: &mut LiveWatch,
        now: u64,
        watched: &[ResolvedWatchChannel],
        seen: &[LiveObservation],
        silent: &HashMap<String, u64>,
        ledger: &mut NotifyLedger,
    ) -> Vec<AlertEvent> {
        lw.channel_live(now, true, watched, seen, silent, ledger, true, |_| false)
    }

    fn no_answer() -> HashMap<String, u64> {
        HashMap::new()
    }

    /// Every account of `channels` answered "not live" at `at`.
    fn quiet(channels: &[ResolvedWatchChannel], at: u64) -> HashMap<String, u64> {
        channels
            .iter()
            .flat_map(|channel| channel.accounts.iter())
            .map(|(platform, id)| (watch_account_ident(platform, id), at))
            .collect()
    }

    fn live(title: &str) -> Vec<LiveObservation> {
        vec![
            LiveObservation {
                platform: "twitch".into(),
                channel_id: "somelogin".into(),
                channel_name: String::new(),
                title: Some(title.into()),
                thumbnail: None,
                start_actual: None,
                is_premiere: false,
            },
            LiveObservation {
                platform: "youtube".into(),
                channel_id: "UCnotwatched".into(),
                channel_name: String::new(),
                title: None,
                thumbnail: None,
                start_actual: None,
                is_premiere: false,
            },
        ]
    }

    #[test]
    fn a_twitch_row_never_carries_a_thumbnail() {
        // The placeholder card is grey until the encoder has run for a while,
        // and the notice leaves before that.
        let status = StatusData {
            twitch: Some(crate::webui::state::TwStatus {
                is_live: true,
                source_state: crate::webui::state::SourceState::Live,
                enable_monitor: false,
                warning_held: false,
                title: Some("夜の配信".into()),
                game: None,
                check_error: None,
                thumbnail: Some("https://example.test/placeholder.jpg".into()),
                channel_name: "夢野あかり".into(),
                channel_id: "somelogin".into(),
                quality: "best".into(),
                area_id: 0,
                area_name: String::new(),
                crop_enabled: false,
                ffmpeg_cache_enabled: false,
                ffmpeg_cache_latency_secs: 0,
            }),
            ..Default::default()
        };
        let rows = observations(&status);
        let twitch = rows.iter().find(|row| row.platform == "twitch").unwrap();
        assert_eq!(twitch.thumbnail, None);
    }

    #[test]
    fn a_channel_remembers_what_it_last_went_live_with() {
        let key = "stream.live:test-recent-titles";
        remember_title(key, "第一场", 1_000);
        remember_title(key, "第二场", 2_000);
        assert_eq!(
            recent_titles(key, 3),
            vec!["第二场".to_string(), "第一场".to_string()]
        );
        // The same title twice is one observation, and it moves to the front.
        remember_title(key, "第一场", 3_000);
        assert_eq!(
            recent_titles(key, 3),
            vec!["第一场".to_string(), "第二场".to_string()]
        );
        // A different channel is a different list.
        assert!(recent_titles("stream.live:someone-else", 3).is_empty());
        // Old titles fall out instead of piling up forever.
        remember_title(key, "很久以前", 1_000);
        let _ = recent_titles(key, 8);
        remember_title(key, "新鲜", 1_000 + RECENT_TITLES_TTL + 1);
        assert!(recent_titles(key, 8).contains(&"新鲜".to_string()));
    }

    #[test]
    fn live_info_carries_the_actual_start() {
        let watched = watch();
        let mut youtube = LiveObservation {
            platform: "youtube".into(),
            channel_id: "UCwatched".into(),
            channel_name: String::new(),
            title: Some("yt".into()),
            thumbnail: None,
            start_actual: Some("2020-01-02T04:05:00Z".into()),
            is_premiere: false,
        };
        let info = watched[0].live_info(&[youtube.clone()]).expect("live");
        assert_eq!(info.start_actual.as_deref(), Some("2020-01-02T04:05:00Z"));
        assert!(!info.is_premiere);
        youtube.start_actual = None;
        youtube.is_premiere = true;
        let info = watched[0].live_info(&[youtube]).unwrap();
        assert_eq!(info.start_actual, None);
        assert!(info.is_premiere);
    }

    #[test]
    fn a_twitch_placeholder_is_not_the_notice_cover_but_a_youtube_one_is() {
        // The overlay row still carries what the platform published; it is the
        // notice's summary that must not turn Twitch's grey stand-in into a
        // cover (the private card and the group card both upload it).
        let watched = watch();
        let twitch = LiveObservation {
            platform: "twitch".into(),
            channel_id: "somelogin".into(),
            channel_name: String::new(),
            title: Some("夜の配信".into()),
            thumbnail: Some("https://example.test/placeholder.jpg".into()),
            start_actual: None,
            is_premiere: false,
        };
        let info = watched[0]
            .live_info(std::slice::from_ref(&twitch))
            .expect("live");
        assert_eq!(info.thumbnail, None);
        let mut youtube = twitch.clone();
        youtube.platform = "youtube".into();
        youtube.channel_id = "UCwatched".into();
        youtube.thumbnail = Some("https://example.test/yt.jpg".into());
        let info = watched[0].live_info(&[twitch, youtube]).expect("live");
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://example.test/yt.jpg"),
            "a real cover from another platform still reaches the notice"
        );
    }

    #[test]
    fn a_premiere_flag_flip_does_not_open_a_second_episode() {
        let mut lw = LiveWatch::default();
        let mut ledger = NotifyLedger::default();
        let w = watch();
        let mut seen = vec![LiveObservation {
            platform: "youtube".into(),
            channel_id: "UCwatched".into(),
            channel_name: String::new(),
            title: Some("premiere".into()),
            thumbnail: None,
            start_actual: Some("2020-01-02T04:05:00Z".into()),
            is_premiere: true,
        }];
        let first = feed(&mut lw, 1_000, &w, &seen, &no_answer(), &mut ledger);
        assert_eq!(first.len(), 1);
        assert!(first[0].extra.live.as_ref().unwrap().is_premiere);
        ledger.record_notified(&first[0].dedup_key(), 1_010);
        seen[0].is_premiere = false;
        assert!(feed(&mut lw, 1_100, &w, &seen, &no_answer(), &mut ledger).is_empty());
        seen[0].is_premiere = true;
        assert!(feed(&mut lw, 1_200, &w, &seen, &no_answer(), &mut ledger).is_empty());
    }

    #[test]
    fn replacement_start_needs_a_confirmed_new_youtube_start() {
        let mut youtube = LiveObservation {
            platform: "youtube".into(),
            channel_id: "UCwatched".into(),
            channel_name: String::new(),
            title: None,
            thumbnail: None,
            start_actual: Some("1970-01-01T00:25:00Z".into()),
            is_premiere: false,
        };
        let watched = watch();
        let replacement = |row: &LiveObservation, at, now| {
            watched[0].replacement_start(std::slice::from_ref(row), at, now)
        };
        assert_eq!(replacement(&youtube, 1_000, 1_500), Some(1_500));
        assert_eq!(replacement(&youtube, 1_500, 2_000), None);
        assert_eq!(replacement(&youtube, 1_000, 1_499), None);
        youtube.channel_id = "UCother".into();
        assert_eq!(replacement(&youtube, 1_000, 2_000), None);
        youtube.channel_id = "UCwatched".into();
        youtube.start_actual = Some("unknown".into());
        assert_eq!(replacement(&youtube, 1_000, 2_000), None);
        youtube.start_actual = None;
        let mut twitch = live("linked").remove(0);
        twitch.start_actual = Some("1970-01-01T00:25:00Z".into());
        assert_eq!(
            watched[0].replacement_start(&[youtube, twitch], 1_000, 2_000),
            None
        );
    }

    #[test]
    fn a_staggered_simulcast_is_one_episode_even_after_takeover() {
        let watched = watch();
        let groups = [(11, "first")];
        let group = group_live_key(&watched[0], 11);
        let mut ledger = NotifyLedger::default();
        let mut detector = LiveWatch::default();
        let twitch = live("first").remove(0);
        let first = feed(
            &mut detector,
            1_000,
            &watched,
            std::slice::from_ref(&twitch),
            &no_answer(),
            &mut ledger,
        );
        for key in &first[0].extra.live.as_ref().unwrap().episode_keys {
            ledger.record_notified(key, 1_000);
        }
        ledger.record_notified(&group, 1_000);
        let mut youtube = live("second").remove(1);
        youtube.channel_id = "UCwatched".into();
        youtube.start_actual = Some(super::super::live_events::rfc3339(1_090));
        let both = [youtube, twitch];
        for (now, seen) in [(1_090, &both[..]), (4_000, &both[..1])] {
            let mut detector = LiveWatch::default();
            assert!(feed(
                &mut detector,
                now,
                &watched,
                seen,
                &no_answer(),
                &mut ledger
            )
            .is_empty());
            let tick = detector.group_live(
                now,
                true,
                &groups,
                &watched,
                seen,
                &no_answer(),
                &mut ledger,
                true,
            );
            assert!(!tick.resolved && tick.events.is_empty());
        }
    }

    #[test]
    fn a_status_name_uses_the_configured_channel_and_hides_a_youtube_id() {
        let named = LiveObservation {
            platform: "youtube".into(),
            channel_id: "UC-WX1CXssCtCtc2TNIRnJzg".into(),
            channel_name: "紡木こかげ".into(),
            title: None,
            thumbnail: None,
            start_actual: None,
            is_premiere: false,
        };
        assert_eq!(named.readable_name().as_deref(), Some("紡木こかげ"));
        let raw = LiveObservation {
            platform: "youtube".into(),
            channel_id: "UC-WX1CXssCtCtc2TNIRnJzg".into(),
            channel_name: String::new(),
            title: None,
            thumbnail: None,
            start_actual: None,
            is_premiere: false,
        };
        assert_eq!(raw.readable_name(), None);
        let twitch = LiveObservation {
            platform: "twitch".into(),
            channel_id: "akarindao".into(),
            channel_name: "夢野あかり".into(),
            title: None,
            thumbnail: None,
            start_actual: None,
            is_premiere: false,
        };
        assert_eq!(twitch.readable_name().as_deref(), Some("夢野あかり"));
    }

    #[test]
    fn one_notice_per_session_and_a_new_one_after_it_ends() {
        let mut lw = LiveWatch::default();
        let mut ledger = NotifyLedger::default();
        let w = watch();
        let events = feed(&mut lw, 1_000, &w, &live("t"), &no_answer(), &mut ledger);
        assert_eq!(events.len(), 1);
        let event = &events[0];
        assert_eq!(event.dedup_key(), "stream.live:configured:主频道");
        assert_eq!(event.kind.severity(), crate::notify::event::Severity::Info);
        assert_eq!(event.extra.live.as_ref().unwrap().name, "主频道");
        // Delivered: the ledger mark opens the session.
        ledger.record_notified(&event.dedup_key(), 1_010);
        // Still live, and a short gap: nothing new.
        assert!(lw
            .channel_live(
                1_100,
                true,
                &w,
                &live("t"),
                &no_answer(),
                &mut ledger,
                true,
                |_| false
            )
            .is_empty());
        assert!(lw
            .channel_live(
                1_400,
                true,
                &w,
                &[],
                &quiet(&w, 1_400),
                &mut ledger,
                true,
                |_| false
            )
            .is_empty());
        assert!(lw
            .channel_live(
                1_500,
                true,
                &w,
                &live("t"),
                &no_answer(),
                &mut ledger,
                true,
                |_| false
            )
            .is_empty());
        // Every source answered "not live" for the hold: the session ends and
        // the next live notifies.
        feed(&mut lw, 2_100, &w, &[], &quiet(&w, 2_100), &mut ledger);
        assert!(session_open(&ledger, &w[0].key()), "the grace is not over");
        feed(
            &mut lw,
            2_100 + END_HOLD_SECS,
            &w,
            &[],
            &quiet(&w, 2_100),
            &mut ledger,
        );
        assert!(!session_open(&ledger, &w[0].key()));
        let again = feed(
            &mut lw,
            2_200 + END_HOLD_SECS,
            &w,
            &live("t2"),
            &no_answer(),
            &mut ledger,
        );
        assert_eq!(again.len(), 1);
    }

    #[test]
    fn silence_from_a_source_that_never_answered_does_not_end_an_episode() {
        // A sender that has just taken over has asked nobody yet. Its silence
        // is not proof that the stream ended, so the shared mark must stay
        // open and the ongoing stream must not be announced again.
        let w = watch();
        let mut ledger = NotifyLedger::default();
        let first = LiveWatch::default().channel_live(
            1_000,
            true,
            &w,
            &live("t"),
            &no_answer(),
            &mut ledger,
            true,
            |_| false,
        );
        assert_eq!(first.len(), 1);
        for key in &first[0].extra.live.as_ref().unwrap().episode_keys {
            ledger.record_notified(key, 1_000);
        }
        let mut taken_over = LiveWatch::default();
        for now in [5_000, 20_000, 100_000] {
            assert!(taken_over
                .channel_live(now, true, &w, &[], &no_answer(), &mut ledger, true, |_| {
                    false
                })
                .is_empty());
            assert!(session_open(&ledger, &w[0].key()));
        }
        assert!(taken_over
            .channel_live(
                100_045,
                true,
                &w,
                &live("t"),
                &no_answer(),
                &mut ledger,
                true,
                |_| false
            )
            .is_empty());
    }

    #[test]
    fn an_answer_older_than_the_announcement_says_nothing() {
        let w = watch();
        let mut ledger = NotifyLedger::default();
        let first = LiveWatch::default().channel_live(
            1_000,
            true,
            &w,
            &live("t"),
            &no_answer(),
            &mut ledger,
            true,
            |_| false,
        );
        for key in &first[0].extra.live.as_ref().unwrap().episode_keys {
            ledger.record_notified(key, 2_000);
        }
        let mut lw = LiveWatch::default();
        // The answer predates the stream it would be closing.
        feed(&mut lw, 2_100, &w, &[], &quiet(&w, 1_900), &mut ledger);
        feed(
            &mut lw,
            2_200 + END_HOLD_SECS,
            &w,
            &[],
            &quiet(&w, 1_900),
            &mut ledger,
        );
        assert!(session_open(&ledger, &w[0].key()));
        // A later answer, one that could have seen the stream, does close it.
        feed(&mut lw, 3_000, &w, &[], &quiet(&w, 3_000), &mut ledger);
        feed(
            &mut lw,
            3_000 + END_HOLD_SECS,
            &w,
            &[],
            &quiet(&w, 3_000 + END_HOLD_SECS),
            &mut ledger,
        );
        assert!(!session_open(&ledger, &w[0].key()));
    }

    #[test]
    fn standbys_and_a_disabled_list_stay_quiet() {
        let mut lw = LiveWatch::default();
        let mut ledger = NotifyLedger::default();
        assert!(lw
            .channel_live(
                1_000,
                true,
                &watch(),
                &live("t"),
                &no_answer(),
                &mut ledger,
                false,
                |_| { false }
            )
            .is_empty());
        assert!(lw
            .channel_live(
                1_000,
                false,
                &watch(),
                &live("t"),
                &no_answer(),
                &mut ledger,
                true,
                |_| false
            )
            .is_empty());
        // A copy is already queued: not twice.
        assert!(lw
            .channel_live(
                1_000,
                true,
                &watch(),
                &live("t"),
                &no_answer(),
                &mut ledger,
                true,
                |_| true
            )
            .is_empty());
    }

    #[test]
    fn a_peer_ledger_mark_suppresses_after_failover() {
        // The old sender announced it; the new sender sees the mark.
        let mut ledger = NotifyLedger::default();
        ledger.record_notified("stream.live:twitch:somelogin", 900);
        let mut lw = LiveWatch::default();
        assert!(lw
            .channel_live(
                1_000,
                true,
                &watch(),
                &live("t"),
                &no_answer(),
                &mut ledger,
                true,
                |_| false
            )
            .is_empty());
    }

    #[test]
    fn linked_platforms_share_one_episode_until_all_are_offline_for_the_grace() {
        let watched = watch();
        let mut lw = LiveWatch::default();
        let mut ledger = NotifyLedger::default();
        let youtube = LiveObservation {
            platform: "youtube".into(),
            channel_id: "UCwatched".into(),
            channel_name: String::new(),
            title: Some("yt title".into()),
            thumbnail: None,
            start_actual: None,
            is_premiere: false,
        };
        let twitch = live("tw title")[0].clone();
        let both = vec![youtube.clone(), twitch.clone(), youtube.clone()];
        let first = feed(&mut lw, 1_000, &watched, &both, &no_answer(), &mut ledger);
        assert_eq!(first.len(), 1);
        assert_eq!(
            first[0].extra.live.as_ref().unwrap().platforms,
            ["youtube", "twitch"]
        );
        for key in &first[0].extra.live.as_ref().unwrap().episode_keys {
            ledger.record_notified(key, 1_001);
        }
        // A different platform remains live well past ten minutes since the
        // first source was seen. It keeps the same channel episode open.
        assert!(lw
            .channel_live(
                1_700,
                true,
                &watched,
                &[twitch],
                &quiet(&watched, 1_700),
                &mut ledger,
                true,
                |_| false
            )
            .is_empty());
        // Both accounts are now answered "not live" for the whole grace.
        feed(
            &mut lw,
            2_200,
            &watched,
            &[],
            &quiet(&watched, 2_200),
            &mut ledger,
        );
        assert!(
            session_open(&ledger, &watched[0].key()),
            "the grace is not over"
        );
        feed(
            &mut lw,
            2_200 + END_HOLD_SECS,
            &watched,
            &[],
            &quiet(&watched, 2_200),
            &mut ledger,
        );
        assert!(watched[0]
            .episode_keys()
            .iter()
            .all(|key| !session_open(&ledger, key)));
        assert_eq!(
            feed(
                &mut lw,
                2_900,
                &watched,
                &[youtube],
                &no_answer(),
                &mut ledger
            )
            .len(),
            1
        );
    }

    #[test]
    fn renamed_entries_keep_the_account_episodes_offline_grace() {
        let old = watch();
        let renamed = named_watch("new name");
        let mut lw = LiveWatch::default();
        let mut ledger = NotifyLedger::default();
        let first = feed(&mut lw, 1_000, &old, &live("t"), &no_answer(), &mut ledger);
        assert_eq!(first.len(), 1);
        for key in &first[0].extra.live.as_ref().unwrap().episode_keys {
            ledger.record_notified(key, 1_000);
        }
        // A long-running worker must retain the recent observation
        // when a configured rename happens during a one-second gap.
        feed(&mut lw, 1_001, &renamed, &[], &no_answer(), &mut ledger);
        assert!(session_open(&ledger, &renamed[0].key()));
        let youtube = vec![LiveObservation {
            platform: "youtube".into(),
            channel_id: "UCwatched".into(),
            channel_name: String::new(),
            title: None,
            thumbnail: None,
            start_actual: None,
            is_premiere: false,
        }];
        assert!(
            feed(
                &mut lw,
                1_002,
                &renamed,
                &youtube,
                &no_answer(),
                &mut ledger
            )
            .is_empty(),
            "a linked source returned inside the grace"
        );
        feed(
            &mut lw,
            1_100,
            &renamed,
            &[],
            &quiet(&renamed, 1_100),
            &mut ledger,
        );
        feed(
            &mut lw,
            1_100 + END_HOLD_SECS - 1,
            &renamed,
            &[],
            &quiet(&renamed, 1_100),
            &mut ledger,
        );
        assert!(session_open(&ledger, &renamed[0].key()), "599 seconds");
        feed(
            &mut lw,
            1_100 + END_HOLD_SECS,
            &renamed,
            &[],
            &quiet(&renamed, 1_100),
            &mut ledger,
        );
        assert!(
            renamed[0]
                .episode_keys()
                .iter()
                .all(|key| !session_open(&ledger, key)),
            "600 seconds"
        );
        assert_eq!(
            feed(
                &mut lw,
                1_100 + END_HOLD_SECS + 1,
                &renamed,
                &youtube,
                &no_answer(),
                &mut ledger
            )
            .len(),
            1,
            "a new episode after the full grace"
        );
    }

    #[test]
    fn already_closed_episode_marks_do_not_change_on_later_offline_ticks() {
        let watched = watch();
        let mut lw = LiveWatch::default();
        let mut ledger = NotifyLedger::default();
        let first = feed(
            &mut lw,
            1_000,
            &watched,
            &live("t"),
            &no_answer(),
            &mut ledger,
        );
        for key in &first[0].extra.live.as_ref().unwrap().episode_keys {
            ledger.record_notified(key, 1_000);
        }
        feed(
            &mut lw,
            1_600,
            &watched,
            &[],
            &quiet(&watched, 1_600),
            &mut ledger,
        );
        feed(
            &mut lw,
            1_600 + END_HOLD_SECS,
            &watched,
            &[],
            &quiet(&watched, 1_600),
            &mut ledger,
        );
        assert!(watched[0]
            .episode_keys()
            .iter()
            .all(|key| !session_open(&ledger, key)));
        let closed = ledger.clone();
        for now in [1_601, 2_000, 5_000] {
            feed(
                &mut lw,
                now,
                &watched,
                &[],
                &quiet(&watched, now),
                &mut ledger,
            );
            assert_eq!(
                ledger, closed,
                "closed marks must not make the worker dirty again"
            );
        }
    }

    #[test]
    fn renaming_back_after_aliases_close_does_not_suppress_the_next_episode() {
        let original = watch();
        let renamed = named_watch("new name");
        let mut lw = LiveWatch::default();
        let mut ledger = NotifyLedger::default();
        let first = feed(
            &mut lw,
            1_000,
            &original,
            &live("t"),
            &no_answer(),
            &mut ledger,
        );
        for key in &first[0].extra.live.as_ref().unwrap().episode_keys {
            ledger.record_notified(key, 1_000);
        }
        feed(&mut lw, 1_001, &renamed, &[], &no_answer(), &mut ledger);
        assert!(lw
            .channel_live(
                1_002,
                true,
                &renamed,
                &live("t"),
                &no_answer(),
                &mut ledger,
                true,
                |_| false
            )
            .is_empty());
        feed(
            &mut lw,
            1_602,
            &renamed,
            &[],
            &quiet(&renamed, 1_602),
            &mut ledger,
        );
        feed(
            &mut lw,
            1_602 + END_HOLD_SECS,
            &renamed,
            &[],
            &quiet(&renamed, 1_602),
            &mut ledger,
        );
        // Only the renamed channel was checked during closure. Its account
        // marks prove that the obsolete original name's episode ended too.
        assert!(!original[0].announced(&ledger));
        let next = feed(
            &mut lw,
            2_300,
            &original,
            &live("new stream"),
            &no_answer(),
            &mut ledger,
        );
        assert_eq!(
            next.len(),
            1,
            "an old name must not resurrect a closed episode"
        );
        for key in &next[0].extra.live.as_ref().unwrap().episode_keys {
            ledger.record_notified(key, 2_300);
        }
        assert!(lw
            .channel_live(
                2_301,
                true,
                &renamed,
                &live("new stream"),
                &no_answer(),
                &mut ledger,
                true,
                |_| false
            )
            .is_empty());
    }

    #[test]
    fn staggered_starts_and_account_keyed_pending_items_do_not_duplicate_a_queued_episode() {
        let watched = watch();
        let mut lw = LiveWatch::default();
        let mut ledger = NotifyLedger::default();
        let first = feed(
            &mut lw,
            1_000,
            &watched,
            &live("t"),
            &no_answer(),
            &mut ledger,
        );
        assert_eq!(first.len(), 1);
        let youtube = vec![LiveObservation {
            platform: "youtube".into(),
            channel_id: "UCwatched".into(),
            channel_name: String::new(),
            title: None,
            thumbnail: None,
            start_actual: None,
            is_premiere: false,
        }];
        for queued_key in [first[0].dedup_key(), "stream.live:twitch:somelogin".into()] {
            assert!(lw
                .channel_live(
                    1_005,
                    true,
                    &watched,
                    &youtube,
                    &no_answer(),
                    &mut ledger,
                    true,
                    |key| key == queued_key
                )
                .is_empty());
        }
        // Pending is not falsely recorded as delivered. A restarted sender
        // can reconstruct the one unsent item, rather than lose the notice.
        assert!(ledger.incidents.is_empty());
        let mut restarted = LiveWatch::default();
        assert_eq!(
            restarted
                .channel_live(
                    1_100,
                    true,
                    &watched,
                    &youtube,
                    &no_answer(),
                    &mut ledger,
                    true,
                    |_| false
                )
                .len(),
            1
        );
    }

    #[test]
    fn an_open_account_mark_covers_the_ongoing_episode_silently_and_survives_restart() {
        let watched = watch();
        let mut ledger = NotifyLedger::default();
        ledger.record_notified("stream.live:twitch:somelogin", 900);
        let youtube = vec![LiveObservation {
            platform: "youtube".into(),
            channel_id: "UCwatched".into(),
            channel_name: String::new(),
            title: None,
            thumbnail: None,
            start_actual: None,
            is_premiere: false,
        }];
        let mut lw = LiveWatch::default();
        assert!(lw
            .channel_live(
                1_000,
                true,
                &watched,
                &youtube,
                &no_answer(),
                &mut ledger,
                true,
                |_| false
            )
            .is_empty());
        assert!(session_open(&ledger, &watched[0].key()));
        assert_eq!(ledger.mark(&watched[0].key()).unwrap().notified_at, 900);
        let serialized = serde_json::to_string(&ledger).unwrap();
        let mut restarted_ledger: NotifyLedger = serde_json::from_str(&serialized).unwrap();
        let mut restarted = LiveWatch::default();
        assert!(restarted
            .channel_live(
                1_200,
                true,
                &watched,
                &live("t"),
                &no_answer(),
                &mut restarted_ledger,
                true,
                |_| false
            )
            .is_empty());
        feed(
            &mut restarted,
            1_799,
            &watched,
            &[],
            &quiet(&watched, 1_799),
            &mut restarted_ledger,
        );
        assert!(
            session_open(&restarted_ledger, &watched[0].key()),
            "the grace is not over"
        );
        feed(
            &mut restarted,
            1_799 + END_HOLD_SECS,
            &watched,
            &[],
            &quiet(&watched, 1_799),
            &mut restarted_ledger,
        );
        assert!(!session_open(&restarted_ledger, &watched[0].key()));
        assert_eq!(
            restarted
                .channel_live(
                    1_799 + END_HOLD_SECS + 1,
                    true,
                    &watched,
                    &youtube,
                    &no_answer(),
                    &mut restarted_ledger,
                    true,
                    |_| false
                )
                .len(),
            1
        );
    }

    #[test]
    fn only_senders_sync_or_close_shared_episode_marks() {
        let mut ledger = NotifyLedger::default();
        ledger.record_notified("stream.live:twitch:somelogin", 900);
        let before = ledger.clone();
        let mut lw = LiveWatch::default();
        assert!(lw
            .channel_live(
                1_000,
                true,
                &watch(),
                &live("t"),
                &no_answer(),
                &mut ledger,
                false,
                |_| false
            )
            .is_empty());
        lw.channel_live(
            2_000,
            true,
            &watch(),
            &[],
            &no_answer(),
            &mut ledger,
            false,
            |_| false,
        );
        assert_eq!(ledger, before);
    }

    #[test]
    fn resolution_uses_current_accounts_and_never_monitors_unavailable_legacy_entries() {
        let mut catalog = WatchCatalog::default();
        catalog.channels.insert(
            "configured".into(),
            WatchPlatforms {
                youtube: Some("UCfirst".into()),
                ..Default::default()
            },
        );
        let config = WatchConfig {
            enabled: true,
            channels: vec![
                WatchChannel::Manual {
                    name: "manual".into(),
                    platforms: WatchPlatforms {
                        youtube: Some("UCnext".into()),
                        twitch: Some("own-login".into()),
                        ..Default::default()
                    },
                },
                WatchChannel::Configured {
                    name: "configured".into(),
                },
                WatchChannel::Configured {
                    name: "missing".into(),
                },
            ],
        };
        assert_eq!(
            resolve_watch(&config, &catalog)[0].accounts,
            [("youtube", "UCfirst".into())]
        );
        catalog.channels.get_mut("configured").unwrap().youtube = Some("UCnext".into());
        let resolved = resolve_watch(&config, &catalog);
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].accounts, [("youtube", "UCnext".into())]);
        let unavailable = vec![LiveObservation {
            platform: "twitch".into(),
            channel_id: "own-login".into(),
            channel_name: String::new(),
            title: None,
            thumbnail: None,
            start_actual: None,
            is_premiere: false,
        }];
        assert!(LiveWatch::default()
            .channel_live(
                999,
                true,
                &resolved,
                &unavailable,
                &no_answer(),
                &mut NotifyLedger::default(),
                true,
                |_| false
            )
            .is_empty());
        let seen = vec![LiveObservation {
            platform: "youtube".into(),
            channel_id: "UCnext".into(),
            channel_name: String::new(),
            title: None,
            thumbnail: None,
            start_actual: None,
            is_premiere: false,
        }];
        let events = LiveWatch::default().channel_live(
            1_000,
            true,
            &resolved,
            &seen,
            &no_answer(),
            &mut NotifyLedger::default(),
            true,
            |_| false,
        );
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].dedup_key(), "stream.live:configured:configured");
    }

    #[test]
    fn statuses_map_to_observations() {
        let status = StatusData {
            bilibili: Default::default(),
            youtube: Some(crate::webui::state::YtStatus {
                is_live: true,
                source_state: crate::webui::state::SourceState::Live,
                enable_monitor: true,
                warning_held: false,
                title: Some("歌枠".into()),
                topic: None,
                check_error: None,
                thumbnail: None,
                channel_name: "主频道".into(),
                channel_id: "UCwatched".into(),
                quality: "best".into(),
                area_id: 0,
                area_name: String::new(),
                crop_enabled: false,
                ffmpeg_cache_enabled: false,
                ffmpeg_cache_latency_secs: 0,
            }),
            twitch: Some(crate::webui::state::TwStatus {
                is_live: true,
                source_state: crate::webui::state::SourceState::Live,
                enable_monitor: true,
                warning_held: false,
                title: Some("hi".into()),
                game: None,
                check_error: None,
                thumbnail: None,
                channel_name: "x".into(),
                channel_id: "SomeLogin".into(),
                quality: "best".into(),
                area_id: 0,
                area_name: String::new(),
                crop_enabled: false,
                ffmpeg_cache_enabled: false,
                ffmpeg_cache_latency_secs: 0,
            }),
            niconico: None,
            priority_channel: None,
        };
        let obs = observations(&status);
        assert_eq!(obs.len(), 1);
        assert_eq!(obs[0].ident(), "twitch:somelogin");
        assert!(
            obs.iter().all(|row| row.platform != "youtube"),
            "YouTube go-live waits for actualStartTime on the watch index"
        );
    }

    #[test]
    fn confirmed_youtube_restart_before_grace_reaches_only_unserved_groups() {
        let watched = watch();
        let groups = [(11, "first"), (22, "second")];
        let mut detector = LiveWatch::default();
        let mut ledger = NotifyLedger::default();
        let previous = group_live_key(&watched[0], 11);
        let current = group_live_key(&watched[0], 22);
        ledger.record_notified(&previous, 1_000);
        ledger.record_notified(&current, 2_305);
        let mut next = live("new").remove(1);
        next.channel_id = "UCwatched".into();
        next.start_actual = Some("1970-01-01T00:38:20Z".into());
        let seen = [next, live("still live").remove(0)];
        let tick = detector.group_live(
            2_310,
            true,
            &groups,
            &watched,
            &seen,
            &no_answer(),
            &mut ledger,
            true,
        );
        assert_eq!(tick.events.len(), 1);
        assert_eq!(tick.events[0].0, 11);
        assert!(tick.resolved);
        assert!(!session_open(&ledger, &previous));
        assert!(session_open(&ledger, &current));
        ledger.record_notified(&previous, 2_311);
        assert!(LiveWatch::default()
            .group_live(
                2_400,
                true,
                &groups,
                &watched,
                &seen,
                &no_answer(),
                &mut ledger,
                true
            )
            .events
            .is_empty());
    }

    #[test]
    fn group_missing_observations_never_close_an_announced_episode() {
        let mut watch = LiveWatch::default();
        let watched = named_watch("主频道");
        let groups = [(11, "synthetic-group")];
        let mut ledger = NotifyLedger::default();
        let key = group_live_key(&watched[0], 11);
        ledger.record_notified(&key, 1000);
        for now in [1001, 1700, 2400] {
            let events = watch.group_live(
                now,
                true,
                &groups,
                &watched,
                &[],
                &no_answer(),
                &mut ledger,
                true,
            );
            assert!(
                !events.resolved,
                "missing source evidence at {now} is not offline"
            );
        }
        assert!(session_open(&ledger, &key));
    }

    #[test]
    fn group_offline_grace_requires_current_answers_from_every_account() {
        let mut watch = LiveWatch::default();
        let watched = named_watch("主频道");
        let groups = [(11, "synthetic-group")];
        let mut ledger = NotifyLedger::default();
        let key = group_live_key(&watched[0], 11);
        ledger.record_notified(&key, 1000);
        for answers in [
            quiet(&watched, 999),
            HashMap::from([("twitch:somelogin".into(), 1001)]),
        ] {
            for now in [1001, 1700] {
                assert!(
                    !watch
                        .group_live(
                            now,
                            true,
                            &groups,
                            &watched,
                            &[],
                            &answers,
                            &mut ledger,
                            true
                        )
                        .resolved
                );
            }
        }
        assert!(
            !watch
                .group_live(
                    2000,
                    true,
                    &groups,
                    &watched,
                    &[],
                    &quiet(&watched, 2000),
                    &mut ledger,
                    true
                )
                .resolved
        );
        assert!(
            !watch
                .group_live(
                    2300,
                    true,
                    &groups,
                    &watched,
                    &[],
                    &no_answer(),
                    &mut ledger,
                    true
                )
                .resolved
        );
        assert!(
            !watch
                .group_live(
                    2600,
                    true,
                    &groups,
                    &watched,
                    &[],
                    &quiet(&watched, 2600),
                    &mut ledger,
                    true
                )
                .resolved
        );
        assert!(
            watch
                .group_live(
                    3200,
                    true,
                    &groups,
                    &watched,
                    &[],
                    &quiet(&watched, 3200),
                    &mut ledger,
                    true
                )
                .resolved
        );
        assert_eq!(
            watch
                .group_live(
                    3201,
                    true,
                    &groups,
                    &watched,
                    &live("next"),
                    &no_answer(),
                    &mut ledger,
                    true
                )
                .events
                .len(),
            1
        );
    }

    #[test]
    fn group_fanout_keeps_its_own_marks_and_obeys_its_own_switch() {
        let mut lw = LiveWatch::default();
        let mut ledger = NotifyLedger::default();
        let w = watch();
        let private = feed(&mut lw, 1_000, &w, &live("t"), &no_answer(), &mut ledger);
        assert_eq!(private.len(), 1);
        ledger.record_notified(&private[0].dedup_key(), 1_000);

        let groups = [(11u32, "openid-11"), (22u32, "openid-22")];
        let tick = lw.group_live(
            1_000,
            true,
            &groups,
            &w,
            &live("t"),
            &no_answer(),
            &mut ledger,
            true,
        );
        let events = tick.events;
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].0, 11);
        assert_eq!(events[1].0, 22);
        assert_eq!(events[0].1, "group.stream.live:configured:主频道:11");
        assert_eq!(events[0].2.name, "主频道");
        assert_eq!(events[1].2.platforms, vec!["twitch".to_string()]);
        // The caller opens the marks after the quota check; the private mark
        // is a different key, so neither list suppresses the other.
        assert!(ledger
            .mark("group.stream.live:configured:主频道:11")
            .is_none());
        for (_, key, _) in &events {
            ledger.record_notified(key, 1_000);
        }
        assert!(ledger
            .mark("group.stream.live:configured:主频道:22")
            .is_some());
        assert!(ledger.mark("stream.live:configured:主频道").is_some());
        assert!(lw
            .group_live(
                1_001,
                true,
                &groups,
                &w,
                &live("t"),
                &no_answer(),
                &mut ledger,
                true
            )
            .events
            .is_empty());

        let fresh = [(33u32, "openid-33")];
        assert!(lw
            .group_live(
                1_002,
                false,
                &fresh,
                &w,
                &live("t"),
                &no_answer(),
                &mut ledger,
                true
            )
            .events
            .is_empty());
        assert!(ledger
            .mark("group.stream.live:configured:主频道:33")
            .is_none());
    }
}
