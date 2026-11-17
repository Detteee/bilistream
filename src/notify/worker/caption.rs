//! One go-live caption, however many destinations ask for it.
//!
//! A streamer on both lists would otherwise pay twice: once for the private
//! notice and once more for the group fan-out. Both flows observe the same
//! `LiveInfo`, so the episode key it already carries is the natural identity —
//! the first caller renders, every later caller waits on the same cell and
//! reuses the answer, and a failed attempt is shared too rather than retried.

use super::super::event::LiveInfo;
use super::super::llm;
use super::super::llm::comment::{self, Brief, Miss};
use super::super::llm::search::Search;
use crate::config::Channel;
use crate::storage::Store;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{watch, Mutex};

/// How long a finished line stays reusable. The private notice and the group
/// fan-out of one observation meet within seconds; a go-live later than this
/// is another episode and gets its own call.
const KEEP_SECS: u64 = 600;

/// How much of the budget the enrichment may spend. A slow Holodex must cost
/// the caption its context, never the line itself.
pub(crate) const MATERIAL_DEADLINE: std::time::Duration = std::time::Duration::from_secs(4);

/// How many past streams one caption asks Holodex for. A single call carries
/// the whole window, so depth is free; the caption needs it to notice a streak
/// (the same game nights in a row, the same partner again) rather than read
/// one title. Holodex caps a page at 50.
const RECENT_STREAMS: usize = 50;

/// Everything one caption needs, owned: the group fan-out renders on a spawned
/// task that cannot borrow the worker.
#[derive(Clone)]
pub(super) struct Caption {
    http: reqwest::Client,
    /// The persona card, read once when the caption is prepared.
    card: Option<String>,
    plan: llm::ReplyPlan,
    /// The cover to send the model, `None` when the route cannot see images.
    cover: Option<String>,
    /// The lookup tool, when the panel has search on: one lookup is allowed
    /// when the model does not know the channel, and it shares the deadline.
    search: Option<std::sync::Arc<Search>>,
    /// Configured group nicknames from channels.json. Caption must not
    /// sole-source display nick from aliases[0]; the ask lists candidates.
    aliases: Vec<String>,
    /// The YouTube channel id (`UC…`) Holodex is asked about. A display name
    /// there is a 404, which is how this enrichment was silently dead once.
    youtube: Option<String>,
    live: LiveInfo,
    /// `stream.live:<kind>:<name>`: the episode this line belongs to, shared by
    /// the private list and every group that watches the same channel.
    episode: String,
    /// OperatorDocs store for optional caption prefer retrieve (All-only).
    store: Arc<Store>,
    sources: llm::knowledge::SourcePlan,
    references: llm::knowledge::reference_usage::Capture,
}

impl Caption {
    pub(super) fn episode(&self) -> &str {
        &self.episode
    }

    /// The one line itself. Bounded by the caller's deadline, never here.
    async fn render(&self, now: u64, deadline: tokio::time::Instant) -> Result<String, Miss> {
        let _activity = crate::notify::assistant_transition::activity::enter(&self.store)
            .map_err(|_| Miss::Unusable)?;
        let card = self.card.as_deref().ok_or(Miss::Unusable)?;
        // What this streamer has been doing lately and who with. Both are
        // context, not a dependency: an empty answer means the caption is
        // written from the notice alone.
        let (recent, collabs) = self.material(now).await;
        // The notice shows a local clock; the model gets the same, not a raw
        // RFC-3339 stamp it would be tempted to read out ("2026-10-29T11:11:20Z").
        let start = self
            .live
            .start_actual
            .as_deref()
            .and_then(super::super::format::unix_secs_from_rfc3339)
            .map(|at| super::super::format::short_time(at, now));
        let collabs = (!collabs.is_empty()).then(|| collabs.join("、"));
        let brief = Brief {
            name: &self.live.name,
            is_premiere: self.live.is_premiere,
            aliases: &self.aliases,
            title: self.live.title.as_deref(),
            platforms: &self.live.platforms,
            recent: &recent,
            collabs: collabs.as_deref(),
            start: start.as_deref(),
            cover: self.cover.as_deref(),
        };
        // Packs∪docs both empty → tip-identical (no retrieve). Prefer active →
        // All-only filter + pin-on-miss under caption caps; never inherits 接话.
        // Footgun: empty packs alone must NOT skip when docs are non-empty.
        let q = comment::caption_query(&brief);
        let knowledge = if q.is_empty() {
            llm::knowledge::Selection::default()
        } else {
            self.sources.caption_measured(&self.store, &q)
        };
        llm::knowledge::reference_usage::scope(
            self.references.clone(),
            comment::live_guarded(
                &self.http,
                card,
                &self.plan,
                self.search.as_deref(),
                &brief,
                &knowledge,
                deadline,
                &|| self.sources.tracker().current(&self.store),
            ),
        )
        .await
    }

    /// The last few dozen streams as one line each, newest first, and who this
    /// channel is live with right now.
    ///
    /// Holodex holds the deep history and the partners, and both calls share
    /// one short deadline. When it does not answer, the uploads probe this
    /// install already runs has the freshest few titles in memory, so the
    /// context still costs nothing; the monitor's own memory is the last resort.
    async fn material(&self, now: u64) -> (Vec<String>, Vec<String>) {
        let own_title = self.live.title.as_deref();
        let own_name = self.live.name.as_str();
        let mut recent: Vec<String> = Vec::new();
        let mut collabs: Vec<String> = Vec::new();
        if let Some(channel) = self.youtube.as_deref() {
            let (streams, live) = tokio::join!(
                tokio::time::timeout(
                    MATERIAL_DEADLINE,
                    crate::plugins::holodex::recent_streams(channel, RECENT_STREAMS),
                ),
                tokio::time::timeout(MATERIAL_DEADLINE, async {
                    if self.live.is_premiere {
                        Ok(Vec::new())
                    } else {
                        crate::plugins::holodex::live_collabs(channel).await
                    }
                },),
            );
            let streams = streams.ok().and_then(Result::ok).unwrap_or_default();
            collabs = live
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default()
                .into_iter()
                .filter(|name| name.as_str() != own_name)
                .collect();
            recent = streams
                .iter()
                .filter(|stream| Some(stream.title.as_str()) != own_title)
                .map(|stream| recent_line(stream, own_name, now))
                .collect();
            if recent.is_empty() {
                recent = crate::plugins::youtube_discovery::recent_uploads(channel, 8)
                    .iter()
                    .filter(|upload| Some(upload.title.as_str()) != own_title)
                    .map(|upload| upload_line(upload, now))
                    .collect();
            }
        }
        if recent.is_empty() {
            recent = super::super::live::recent_titles(&self.episode, 8)
                .into_iter()
                .filter(|title| Some(title.as_str()) != own_title)
                .map(|title| format!("《{title}》"))
                .collect();
        }
        (recent, collabs)
    }
}

/// One line's shared state: `None` while the model is thinking, the answer or
/// the reason once it is done.
type Value = Option<
    Result<
        (
            String,
            llm::live::Guard,
            llm::knowledge::reference_usage::Capture,
        ),
        Miss,
    >,
>;

/// The shared captions of one worker, keyed by episode.
///
/// The render runs in its own task, so no caller owns the clock any more: a
/// notice that stops waiting does not cancel the call, and the group card that
/// asks a moment later joins the same render instead of paying for a second.
#[derive(Default)]
pub(super) struct Captions {
    slots: Mutex<HashMap<String, (u64, watch::Sender<Value>)>>,
}

impl Captions {
    /// Start — or join — this episode's render and hand back a handle.
    pub(super) async fn start(&self, caption: &Caption, now: u64) -> Pending {
        let mut slots = self.slots.lock().await;
        slots.retain(|_, (made_at, _)| now.saturating_sub(*made_at) < KEEP_SECS);
        if let Some((_, tx)) = slots.get(caption.episode()) {
            return Pending {
                episode: caption.episode().to_string(),
                name: caption.live.name.clone(),
                rx: tx.subscribe(),
            };
        }
        let (tx, rx) = watch::channel(None);
        slots.insert(caption.episode().to_string(), (now, tx.clone()));
        drop(slots);
        let episode = caption.episode().to_string();
        let name = caption.live.name.clone();
        let log_name = name.clone();
        let caption = caption.clone();
        tokio::spawn(async move {
            let started = std::time::Instant::now();
            let deadline = tokio::time::Instant::now()
                + std::time::Duration::from_secs(super::COMMENT_CAP_SECS);
            let result = tokio::time::timeout_at(deadline, caption.render(now, deadline))
                .await
                // The deadline is the caption's own, not the relay's: say so.
                .unwrap_or(Err(Miss::Late));
            // One record per episode, whoever ended up asking first: the
            // notice text and the log line can never disagree.
            match &result {
                Ok(line) => tracing::info!(
                    "开播评论已生成：{}（{} 字、用时 {}）",
                    crate::logging::safe_text(&log_name, 40),
                    line.chars().count(),
                    crate::logging::human_elapsed(started.elapsed())
                ),
                Err(miss) => tracing::info!(
                    "开播评论没生成：{}（{}）；这条照常发出",
                    crate::logging::safe_text(&log_name, 40),
                    miss.what()
                ),
            }
            let store = Arc::clone(&caption.store);
            let tracker = caption.sources.tracker();
            let guard: llm::live::Guard = Arc::new(move || tracker.current(&store));
            let _ = tx.send(Some(
                result.map(|line| (line, guard, caption.references.clone())),
            ));
        });
        Pending { episode, name, rx }
    }
}

/// A handle on one episode's render.
pub(super) struct Pending {
    episode: String,
    name: String,
    rx: watch::Receiver<Value>,
}

impl Pending {
    pub(super) fn episode(&self) -> &str {
        &self.episode
    }

    pub(super) fn name(&self) -> &str {
        &self.name
    }

    /// The answer if the model is done, `None` while it is still thinking.
    pub(super) fn settled(&self) -> Option<Result<String, Miss>> {
        self.rx.borrow().as_ref().map(|result| match result {
            Ok((line, current, _)) if current() => Ok(line.clone()),
            Ok(_) => Err(Miss::Unusable),
            Err(miss) => Err(*miss),
        })
    }

    pub(super) fn references(&self) -> Option<llm::knowledge::reference_usage::Capture> {
        self.rx
            .borrow()
            .as_ref()
            .and_then(|result| result.as_ref().ok())
            .map(|(_, _, references)| references.clone())
    }

    pub(super) fn current_guard(&self) -> llm::live::Guard {
        let receiver = self.rx.clone();
        Arc::new(move || {
            receiver
                .borrow()
                .as_ref()
                .is_some_and(|result| result.as_ref().is_ok_and(|(_, current, _)| current()))
        })
    }

    /// Wait for the model. Bounded by the render task's own deadline, so this
    /// cannot run past `COMMENT_CAP_SECS`.
    pub(super) async fn line(&mut self) -> Result<String, Miss> {
        loop {
            if let Some(value) = self.settled() {
                return value;
            }
            if self.rx.changed().await.is_err() {
                // The cache dropped the slot without an answer (the worker is
                // shutting down); treat it as the deadline it never got to.
                return Err(Miss::Late);
            }
        }
    }

    /// Wait at most this long; `Miss::Late` only means "not ready yet".
    pub(super) async fn line_within(&mut self, secs: u64) -> Result<String, Miss> {
        match tokio::time::timeout(std::time::Duration::from_secs(secs), self.line()).await {
            Ok(result) => result,
            Err(_) => Err(Miss::Late),
        }
    }
}

/// A notice that went out alone: the line is still being written and is sent
/// as one short message as soon as it lands.
pub(super) struct FollowUp {
    pub(super) name: String,
    pub(super) pending: Pending,
    /// Dropped after this moment, so a stuck slot cannot pin memory forever.
    pub(super) until: u64,
}

impl FollowUp {
    /// `grace` is the panel's number for this batch, so a follow-up lives as
    /// long as the render can plus that wait plus a minute of slack.
    pub(super) fn new(pending: Pending, now: u64, grace: u64) -> Self {
        Self {
            name: pending.name.clone(),
            pending,
            until: now + super::COMMENT_CAP_SECS + grace + 60,
        }
    }
}

impl super::Worker {
    /// The caption attempt for one go-live. The switch itself is checked by
    /// the two callers: a caption built here is always worth attempting, and
    /// its failure reason is always worth a log line.
    pub(super) fn caption(&self, live: LiveInfo) -> Caption {
        // A cover makes the line better, not possible: without a vision route
        // the same call runs text-only rather than skipping the caption.
        let plan = llm::plan_routes(&self.cfg.llm, &self.llm_providers);
        let cover = live.thumbnail.clone();
        let episode = live.episode_keys.first().cloned().unwrap_or_else(|| {
            format!(
                "stream.live:{}:{}",
                live.platforms.first().map(String::as_str).unwrap_or("live"),
                live.name
            )
        });
        let roster = roster_entry(&self.store, &live.name);
        // C-D4: keep every configured alias as a candidate; do not collapse to
        // aliases[0] as the sole natural nick for the caption line.
        let aliases = roster
            .as_ref()
            .map(|channel| {
                let mut seen = std::collections::HashSet::new();
                channel
                    .aliases
                    .iter()
                    .map(|alias| alias.trim().to_string())
                    .filter(|alias| !alias.is_empty() && seen.insert(alias.clone()))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        // Holodex needs the channel id, never the display name: this install
        // keeps the pairing only in the roster.
        let youtube = roster
            .as_ref()
            .and_then(|channel| channel.platforms.youtube.as_deref())
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string)
            .or_else(|| {
                // A watch entry may already be the id itself.
                (live.name.starts_with("UC") && live.name.len() >= 20).then(|| live.name.clone())
            });
        let sources = llm::knowledge::SourcePlan::of(&self.cfg.llm);
        let references = llm::knowledge::reference_usage::Capture::new(
            Arc::clone(&self.store),
            sources.tracker(),
        );
        Caption {
            http: self.llm_http.clone(),
            card: llm::persona(&self.store).ok(),
            plan,
            cover,
            search: super::super::llm::search_of(&self.cfg.llm, &self.llm_search_keys),
            aliases,
            youtube,
            live,
            episode,
            store: Arc::clone(&self.store),
            sources,
            references,
        }
    }
}

/// The roster entry for a channel, from `channels.json`.
///
/// Read at attempt time, not cached: a go-live is rare and the panel is the
/// one place the operator edits these, so the newest file always wins. A
/// missing or unreadable roster just means the caption uses the title and
/// skips the Holodex enrichment.
fn roster_entry(store: &Store, name: &str) -> Option<Channel> {
    let document = store.read("channels.json").ok()??;
    let roster: crate::config::ChannelsData = serde_json::from_value(document.value).ok()?;
    roster
        .channels
        .into_iter()
        .find(|channel| channel.name.trim() == name.trim())
}

/// How long before the notice a stream started, in words the model can use.
fn ago(at: u64, now: u64) -> String {
    match now.saturating_sub(at) / 86_400 {
        0 => "今天".to_string(),
        1 => "昨天".to_string(),
        days if days < 14 => format!("{days} 天前"),
        _ => "更早".to_string(),
    }
}

/// One past stream as the caption reads it: "昨天 《杂谈》，和 花芽すみれ ".
///
/// The streamer's own name is dropped from the collabs: Holodex sometimes
/// lists the channel itself among the mentions, and "和 橘ひなの 一起" would
/// read as somebody else.
fn recent_line(stream: &crate::plugins::holodex::RecentStream, own: &str, now: u64) -> String {
    let mut line = String::new();
    if let Some(at) = stream.at {
        line.push_str(&ago(at, now));
        line.push(' ');
    }
    line.push('《');
    line.push_str(&stream.title);
    line.push('》');
    let others: Vec<&str> = stream
        .collabs
        .iter()
        .map(String::as_str)
        .filter(|name| *name != own)
        .collect();
    if !others.is_empty() {
        line.push_str("，和 ");
        line.push_str(&others.join("、"));
        line.push(' ');
    }
    line
}

/// A probe upload as the caption reads it: "3 天前 《标题》".
fn upload_line(upload: &crate::plugins::youtube_discovery::Upload, now: u64) -> String {
    match upload.at {
        Some(at) => format!("{} 《{}》", ago(at, now), upload.title),
        None => format!("《{}》", upload.title),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::holodex::RecentStream;
    use crate::plugins::youtube_discovery::Upload;

    fn stream(title: &str, at: Option<u64>, collabs: &[&str]) -> RecentStream {
        RecentStream {
            title: title.to_string(),
            at,
            collabs: collabs.iter().map(|name| name.to_string()).collect(),
        }
    }

    #[test]
    fn a_past_stream_reads_as_when_what_and_with_whom() {
        let now = 1_800_000_000;
        let line = recent_line(
            &stream("杂谈", Some(now - 86_400), &["花芽すみれ"]),
            "橘ひなの",
            now,
        );
        assert_eq!(line, "昨天 《杂谈》，和 花芽すみれ ");

        let no_time = recent_line(&stream("歌回", None, &[]), "橘ひなの", now);
        assert_eq!(no_time, "《歌回》");

        // Holodex sometimes lists the channel itself: it is not a partner.
        let only_self = recent_line(&stream("歌回", None, &["橘ひなの"]), "橘ひなの", now);
        assert_eq!(only_self, "《歌回》");
    }

    #[test]
    fn a_probe_upload_reads_as_when_and_what_without_partners() {
        let now = 1_800_000_000;
        assert_eq!(
            upload_line(
                &Upload {
                    title: "旧标题".to_string(),
                    at: Some(now - 3 * 86_400)
                },
                now
            ),
            "3 天前 《旧标题》"
        );
        assert_eq!(
            upload_line(
                &Upload {
                    title: "无时间".to_string(),
                    at: None
                },
                now
            ),
            "《无时间》"
        );
    }

    #[test]
    fn how_long_ago_is_said_in_words_not_stamps() {
        let now = 1_800_000_000;
        assert_eq!(ago(now, now), "今天");
        assert_eq!(ago(now - 86_400, now), "昨天");
        assert_eq!(ago(now - 3 * 86_400, now), "3 天前");
        assert_eq!(ago(now - 40 * 86_400, now), "更早");
    }
}
