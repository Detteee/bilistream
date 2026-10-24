//! Niconico programs this process watched end.
//!
//! The push loop is the only thing here that sees a relayed program end: it
//! reads the source, and the source answers that it is not live any more. That
//! is the strongest evidence the process can get — stronger than either page,
//! because both lag it: the channel listing keeps an ended program in 放送中
//! for minutes (measured ~3 min on 2026-10-24), and a listing cached just
//! before the end keeps answering for `LIVE_PROBE` after it. Without a record
//! of the end, that stale answer outranks a live YouTube
//! (see `runtime::select_stream`) and the finished program is relayed again as
//! a new Bilibili broadcast.
//!
//! So the id is remembered here and every later reading of it is refused,
//! wherever the reading comes from: the plugin's own status answer
//! (`niconico::get_niconico_status_mode`), the monitor's cached listings
//! (`niconico_live::status_now`) and the list overlay
//! (`niconico_live::withhold_ended`).
//!
//! Keyed by `lv` id: a Niconico program never resumes once it has ended — a new
//! broadcast is a new id — so the id alone is the right key, and it keeps
//! holding if the channel's configuration changes.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use crate::plugins::source_status::SourceStatus;

/// How long an ended program stays refused. It must outlast the two stale
/// answers above (`LIVE_PROBE` = 5 min, page lag ~3 min) with margin, and the
/// in-process error window (`STREAM_END_ERROR_WINDOW` = 10 min) so a program
/// that ended while the source was unreachable stays refused through the
/// retries. It is also the bound on a wrong record: only a reading that
/// positively said offline writes one, and this is how long it could cost.
const ENDED_TTL: Duration = Duration::from_secs(15 * 60);

static ENDED: LazyLock<Mutex<HashMap<String, Instant>>> = LazyLock::new(Default::default);

/// Records that `live_id` ended at `now`, dropping the records that expired.
fn note_at(ended: &mut HashMap<String, Instant>, live_id: &str, now: Instant) {
    ended.retain(|_, at| now.saturating_duration_since(*at) < ENDED_TTL);
    ended.insert(live_id.to_string(), now);
}

fn ended_at(ended: &HashMap<String, Instant>, live_id: &str, now: Instant) -> bool {
    ended
        .get(live_id)
        .is_some_and(|at| now.saturating_duration_since(*at) < ENDED_TTL)
}

/// Records that `live_id` ended. Only a reading that positively said offline
/// may call this: a request that merely failed proves nothing.
pub fn note_ended(live_id: &str) {
    let id = live_id.trim();
    if id.is_empty() {
        return;
    }
    let now = Instant::now();
    let mut ended = ENDED.lock().unwrap_or_else(|e| e.into_inner());
    note_at(&mut ended, id, now);
}

/// Whether `live_id` was watched end within `ENDED_TTL`.
pub fn is_ended(live_id: &str) -> bool {
    let now = Instant::now();
    let ended = ENDED.lock().unwrap_or_else(|e| e.into_inner());
    ended_at(&ended, live_id.trim(), now)
}

/// A status naming an ended program is not live, whatever produced it.
pub fn refuse_ended(status: SourceStatus) -> SourceStatus {
    if status.is_live && status.video_id.as_deref().is_some_and(is_ended) {
        SourceStatus::OFFLINE
    } else {
        status
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn live(live_id: &str) -> SourceStatus {
        SourceStatus {
            is_live: true,
            topic: None,
            title: Some("放送中".to_string()),
            m3u8_url: Some(format!("https://live.nicovideo.jp/watch/{}", live_id)),
            start_time: None,
            video_id: Some(live_id.to_string()),
        }
    }

    #[test]
    fn an_ended_program_is_not_live_whatever_names_it() {
        let now = Instant::now();
        let mut ended = HashMap::new();
        note_at(&mut ended, "lv111", now);

        assert!(ended_at(&ended, "lv111", now));
        assert!(!ended_at(&ended, "lv222", now));
    }

    #[test]
    fn a_record_stops_counting_after_its_ttl() {
        let now = Instant::now();
        let mut ended = HashMap::new();
        note_at(&mut ended, "lv111", now);

        assert!(ended_at(
            &ended,
            "lv111",
            now + ENDED_TTL - Duration::from_secs(1)
        ));
        assert!(!ended_at(&ended, "lv111", now + ENDED_TTL));
    }

    #[test]
    fn expired_records_are_dropped_when_a_new_one_is_written() {
        let now = Instant::now();
        let mut ended = HashMap::new();
        note_at(&mut ended, "lv111", now);
        note_at(&mut ended, "lv222", now + ENDED_TTL);

        assert_eq!(ended.len(), 1);
        assert!(ended_at(&ended, "lv222", now + ENDED_TTL));
    }

    #[test]
    fn only_a_live_status_naming_an_ended_program_is_refused() {
        note_ended("lv333");

        assert!(!refuse_ended(live("lv333")).is_live);
        assert!(refuse_ended(live("lv444")).is_live);

        let mut offline = live("lv333");
        offline.is_live = false;
        assert!(refuse_ended(offline).video_id.is_some());

        let mut no_id = live("lv333");
        no_id.video_id = None;
        assert!(refuse_ended(no_id).is_live);
    }
}
