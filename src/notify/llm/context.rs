//! What one reply is about, and what it was given.
//!
//! Two small pieces sit between the worker's [`super::Job`] and the prompt:
//!
//! * [`Asked`] — the one definition of "what is being asked" this turn. Every
//!   retriever reads it, so memory recall, knowledge and memes cannot each
//!   decide on their own whether the quoted message or the room counts.
//! * [`Manifest`] — after the prompt is built, which reference sections went
//!   in and how big they were. A small ring per group keeps the last few for
//!   the panel. Keys, sizes and counts only: never text, ids or openids.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};

use super::prompt::Section;
use super::room;

/// Member lines of the room that join the recall query. Pure keyword matching
/// has no embedding to fall back on, so the room is the only thing that turns
/// 「还记得吗」 into a lookup; a few lines are enough.
const WINDOW_LINES: usize = 6;
const WINDOW_CHARS: usize = 240;
const WINDOW_LINE_CHARS: usize = 40;

/// Manifests kept per group, and groups kept at all.
const MANIFESTS_PER_GROUP: usize = 8;
const MANIFEST_GROUPS: usize = 64;

/// What this turn asks, in the pieces retrievers choose from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Asked {
    /// What the member typed.
    pub(crate) line: String,
    /// What they quoted, when they quoted something with words in it.
    pub(crate) quote: Option<String>,
    /// The room just before this line: member lines, oldest first, joined.
    pub(crate) window: String,
    /// The judge's search phrasing, when the judged path produced one.
    pub(crate) brief_query: Option<String>,
}

impl Asked {
    pub(crate) fn new(
        line: &str,
        quote: Option<&room::Quoted>,
        transcript: &room::Transcript,
        brief: Option<&super::brief::Brief>,
    ) -> Self {
        Self {
            line: line.to_string(),
            quote: quote
                .map(|quote| quote.text.trim().to_string())
                .filter(|text| !text.is_empty()),
            window: window_of(transcript),
            brief_query: brief
                .map(|brief| brief.search_query.trim().to_string())
                .filter(|query| !query.is_empty()),
        }
    }

    /// The member's words, then the words they quoted. 「真的吗」 under a quoted
    /// claim matches nothing on its own.
    pub(crate) fn focus(&self) -> String {
        match &self.quote {
            Some(quote) => format!("{} {quote}", self.line),
            None => self.line.clone(),
        }
    }

    /// Keep the member's exact words and quote. The bounded recent topic and
    /// judge phrase add retrieval context; neither replaces the original ask.
    pub(crate) fn knowledge_query(&self) -> String {
        let mut query = self.focus();
        for hint in [Some(self.window.as_str()), self.brief_query.as_deref()]
            .into_iter()
            .flatten()
        {
            let hint = hint.trim();
            if !hint.is_empty() && !query.contains(hint) {
                query.push(' ');
                query.extend(hint.chars().take(WINDOW_CHARS));
            }
        }
        query
    }
}

/// What the room was talking about just before this turn, oldest first.
/// Humans are the evidence of a topic, and so is a go-live notice: it is what
/// the group was just told about, so 「还记得那个台吗」 must be able to find it.
/// Our own chatter and other bots stay out.
fn window_of(transcript: &room::Transcript) -> String {
    let mut window: Vec<String> = Vec::with_capacity(WINDOW_LINES);
    let mut used = 0usize;
    for said in transcript.said.iter().rev() {
        if window.len() >= WINDOW_LINES || used >= WINDOW_CHARS {
            break;
        }
        let line = &said.line;
        let topical = matches!(line.speaker, room::Speaker::Member(_)) || line.notice;
        let text = line.text.trim();
        if !topical || text.is_empty() {
            continue;
        }
        let text: String = text.chars().take(WINDOW_LINE_CHARS).collect();
        used += text.chars().count();
        window.push(text);
    }
    window.reverse();
    window.join(" ")
}

/// What one reply was given.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Manifest {
    pub(crate) at: u64,
    /// The door that opened this reply (`mention`, `judged`, …).
    pub(crate) trigger: &'static str,
    pub(crate) sections: Vec<Section>,
    /// Characters of the reference block's sections combined.
    pub(crate) total: usize,
}

impl Manifest {
    pub(crate) fn new(at: u64, trigger: &'static str, sections: Vec<Section>) -> Self {
        let total = sections.iter().map(|section| section.chars).sum();
        Self {
            at,
            trigger,
            sections,
            total,
        }
    }
}

/// The panel's name for a section key: the same 【…】 heading the model reads.
pub(crate) fn section_label(key: &str) -> &'static str {
    match key {
        "snapshot" => "直播摘要",
        "aliases" => "群里叫法",
        "transcript" => "群聊记录",
        "pins" => "置顶",
        "recall" => "你记得的",
        "speaker" => "发言人",
        "knowledge" => "频道知识",
        "memes" => "梗参考",
        "brief" => "这次怎么接",
        "image_description" => "本轮图片描述",
        "image_source" => "图片来源",
        "image_coverage" => "画面采样范围",
        "image_meaning" => "本群图片用法",
        "stickers" => "可用表情",
        "how" => "怎么聊",
        "turn" => "本轮",
        _ => "其他",
    }
}

fn manifests() -> &'static Mutex<HashMap<super::memory::Scope, VecDeque<Manifest>>> {
    static RING: OnceLock<Mutex<HashMap<super::memory::Scope, VecDeque<Manifest>>>> =
        OnceLock::new();
    RING.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Keep `manifest` as the newest for this group. When too many groups are
/// tracked, the one whose newest manifest is oldest goes first.
pub(crate) fn record(local_id: u32, manifest: Manifest) {
    record_scope(super::memory::Scope::Group(local_id), manifest);
}

pub(crate) fn record_scope(local_id: super::memory::Scope, manifest: Manifest) {
    let mut ring = manifests()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !ring.contains_key(&local_id) && ring.len() >= MANIFEST_GROUPS {
        let stalest = ring
            .iter()
            .min_by_key(|(_, kept)| kept.back().map_or(0, |manifest| manifest.at))
            .map(|(id, _)| *id);
        if let Some(id) = stalest {
            ring.remove(&id);
        }
    }
    let kept = ring.entry(local_id).or_default();
    kept.push_back(manifest);
    while kept.len() > MANIFESTS_PER_GROUP {
        kept.pop_front();
    }
}

/// Every tracked group's manifests, newest first, for the panel.
pub(crate) fn recent() -> Vec<(u32, Vec<Manifest>)> {
    let ring = manifests()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut out: Vec<(u32, Vec<Manifest>)> = ring
        .iter()
        .filter_map(|(id, kept)| match id {
            super::memory::Scope::Group(id) => Some((*id, kept.iter().rev().cloned().collect())),
            _ => None,
        })
        .collect();
    out.sort_by_key(|(id, _)| *id);
    out
}

pub(crate) fn bili_recent(room: u64) -> serde_json::Value {
    let ring = manifests().lock().unwrap_or_else(|p| p.into_inner());
    let rows=ring.get(&super::memory::Scope::Bilibili(room)).into_iter().flatten().rev()
        .map(|manifest|serde_json::json!({"at":manifest.at,"trigger":manifest.trigger,"total":manifest.total,
            "sections":manifest.sections.iter().map(|s|serde_json::json!({"key":s.key,"chars":s.chars,"items":s.items})).collect::<Vec<_>>()})).collect::<Vec<_>>();
    serde_json::json!(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn transcript(lines: Vec<room::LogLine>) -> room::Transcript {
        room::Transcript {
            said: lines
                .into_iter()
                .map(|line| room::Said {
                    line,
                    gap_before_secs: None,
                    skipped_before: 0,
                })
                .collect(),
            quiet_for: None,
            omissions: Vec::new(),
        }
    }

    #[test]
    fn the_focus_carries_the_quote_and_the_window_only_people_and_notices() {
        let room = transcript(vec![
            room::LogLine::member(1, Some("a"), "OreApo 今晚播吗", false, false, "m1"),
            room::LogLine::bot(2, "我不确定", "b1"),
            room::LogLine::notice(3, "某某开播了", "n1"),
            room::LogLine::other_bot(4, "别的 bot", "o1"),
        ]);
        let quote = room::Quoted {
            text: "OreApo 是两个人的组合".to_string(),
            ours: true,
        };
        let asked = Asked::new("真的吗", Some(&quote), &room, None);
        assert_eq!(asked.focus(), "真的吗 OreApo 是两个人的组合");
        assert_eq!(asked.window, "OreApo 今晚播吗 某某开播了");
        assert!(asked.knowledge_query().starts_with(&asked.focus()));
        assert!(asked.knowledge_query().contains(&asked.window));
    }

    #[test]
    fn the_judges_hint_augments_original_words_and_quote() {
        let brief = super::super::brief::Brief {
            search_query: "OreApo 成员".to_string(),
            ..Default::default()
        };
        let asked = Asked::new("那俩是谁", None, &room::Transcript::default(), Some(&brief));
        assert_eq!(asked.knowledge_query(), "那俩是谁 OreApo 成员");
        assert_eq!(asked.focus(), "那俩是谁");
    }

    #[test]
    fn manifests_keep_the_newest_few_per_group() {
        let group = 9_001;
        for at in 0..(MANIFESTS_PER_GROUP as u64 + 3) {
            let sections = vec![Section {
                key: "transcript",
                chars: 10 + at as usize,
                items: 2,
            }];
            record(group, Manifest::new(at, "mention", sections));
        }
        let mine = recent()
            .into_iter()
            .find(|(id, _)| *id == group)
            .map(|(_, kept)| kept)
            .unwrap_or_default();
        assert_eq!(mine.len(), MANIFESTS_PER_GROUP);
        assert_eq!(mine[0].at, MANIFESTS_PER_GROUP as u64 + 2);
        assert_eq!(mine[0].total, 10 + MANIFESTS_PER_GROUP + 2);
    }
}
