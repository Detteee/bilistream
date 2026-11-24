//! Learning input is independent of the reply transcript. Complete source events
//! survive transcript eviction; only the exact sealed set is later consumed.
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};

use super::super::room::LogLine;

pub(crate) const RAW_EVENTS: usize = 256;
const RAW_BYTES: usize = 64 * 1024;
const ALL_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const AGE: u64 = 600;
pub(crate) const SEALED_EVENTS: usize = 64;
pub(crate) const SOURCE_CHARS: usize = 8000;
pub(crate) const CONTEXT_EVENTS: usize = 8;
pub(crate) const CONTEXT_CHARS: usize = 1600;
static HELD_BYTES: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug, Default)]
pub(crate) struct Buffer {
    events: VecDeque<LogLine>,
    background: VecDeque<LogLine>,
    seen: VecDeque<(String, u64)>,
    bytes: usize,
    pub(crate) received: u64,
    pub(crate) dropped: u64,
}

fn cost(line: &LogLine) -> usize {
    line.text.len()
        + line.msg_id.len()
        + line.reply_to.as_ref().map_or(0, String::len)
        + line
            .observed_name
            .as_ref()
            .map_or(0, |name| name.value.len())
        + line
            .relay_context
            .as_ref()
            .map_or(0, |context| context.bytes())
}
fn reaction(text: &str) -> bool {
    let text = text.trim();
    text.is_empty()
        || matches!(text.to_ascii_lowercase().as_str(), "ok" | "gg" | "lol")
        || text
            .chars()
            .all(|ch| "哈啊哦嗯噢呃呵嘿嘻草艹笑6!?！？~～.。… ".contains(ch))
}

fn informative(line: &LogLine) -> bool {
    let text = line.text.trim();
    !reaction(text)
        && !question(text)
        && ([
            "是指", "意思", "叫作", "称为", "更正", "实际", "不是", "：", ":", "=",
        ]
        .iter()
        .any(|term| text.contains(term))
            || (text.chars().count() >= 24
                || text.contains(['，', '。', '；'])
                || line
                    .relay_context
                    .as_ref()
                    .is_some_and(|context| context.valid_for(context.room_id, line.at)))
                && text
                    .chars()
                    .filter(|ch| ch.is_alphanumeric())
                    .collect::<HashSet<_>>()
                    .len()
                    >= 8)
}

pub(super) fn question(text: &str) -> bool {
    let text = text.trim();
    text.ends_with(['?', '？'])
        || !text.contains(['，', ',', '。', '.', '；', ';', '\n'])
            && [
                "什么时候",
                "何时",
                "怎么",
                "什么",
                "谁",
                "哪里",
                "哪天",
                "多久",
                "多少",
                "是否",
            ]
            .iter()
            .any(|word| text.contains(word))
}

pub(crate) fn required(lines: &[LogLine], background: &[LogLine]) -> Option<HashSet<String>> {
    let mut selected = lines
        .iter()
        .enumerate()
        .find(|(_, line)| informative(line))
        .map(|(index, line)| (index, HashSet::from([line.msg_id.clone()])));
    let mut consider = |index: usize, prior: &LogLine, line: &LogLine| {
        let first = lines
            .iter()
            .position(|held| held.msg_id == prior.msg_id)
            .unwrap_or(index)
            .min(index);
        if selected
            .as_ref()
            .is_none_or(|(selected, ids)| first < *selected || first == *selected && ids.len() == 1)
        {
            selected = Some((
                first,
                HashSet::from([prior.msg_id.clone(), line.msg_id.clone()]),
            ));
        }
    };
    for (index, line) in lines
        .iter()
        .enumerate()
        .filter(|(_, line)| !reaction(&line.text))
    {
        if let Some(prior) = lines
            .iter()
            .chain(background)
            .find(|prior| line.reply_to.as_ref() == Some(&prior.msg_id) && !reaction(&prior.text))
        {
            consider(index, prior, line);
        }
    }
    for (index, line) in lines.iter().enumerate().filter(|(_, line)| {
        line.reply_to.is_none() && !question(&line.text) && !reaction(&line.text)
    }) {
        if let Some(prior) = lines[..index]
            .iter()
            .rev()
            .chain(background.iter().rev())
            .take(CONTEXT_EVENTS)
            .find(|prior| {
                question(&prior.text)
                    && prior
                        .text
                        .chars()
                        .filter(|character| character.is_alphanumeric())
                        .count()
                        >= 4
                    && line.at.checked_sub(prior.at).is_some_and(|age| age <= 90)
            })
        {
            consider(index, prior, line);
        }
    }
    selected.map(|(_, ids)| ids)
}

impl Buffer {
    fn remove_background_front(&mut self) {
        if let Some(line) = self.background.pop_front() {
            let bytes = cost(&line);
            self.bytes -= bytes;
            HELD_BYTES.fetch_sub(bytes, Ordering::AcqRel);
        }
    }
    fn remove_front(&mut self, dropped: bool) {
        if let Some(line) = self.events.pop_front() {
            let bytes = cost(&line);
            self.bytes -= bytes;
            HELD_BYTES.fetch_sub(bytes, Ordering::AcqRel);
            self.dropped += u64::from(dropped);
        }
    }
    fn expire(&mut self, now: u64) {
        while self
            .background
            .front()
            .is_some_and(|line| now.saturating_sub(line.at) > AGE)
        {
            self.remove_background_front();
        }
        while self
            .events
            .front()
            .is_some_and(|line| now.saturating_sub(line.at) > AGE)
        {
            self.remove_front(true);
        }
        while self
            .seen
            .front()
            .is_some_and(|(_, at)| now.saturating_sub(*at) > AGE)
        {
            self.seen.pop_front();
        }
    }
    pub(crate) fn push(&mut self, mut line: LogLine, now: u64) {
        self.expire(now);
        if line.msg_id.is_empty() || line.msg_id.len() > 512 {
            return;
        }
        let observed = self.seen.iter().any(|(id, _)| id == &line.msg_id);
        let duplicate = observed
            || self
                .events
                .iter()
                .chain(&self.background)
                .any(|old| old.msg_id == line.msg_id);
        // Remember every observed platform identity, including commands,
        // notices and bot output. A weaker duplicate cannot promote an event
        // already known to be ineligible into human learning evidence.
        if !observed {
            self.seen.push_back((line.msg_id.clone(), now));
            while self.seen.len() > 2 * RAW_EVENTS {
                self.seen.pop_front();
            }
        }
        if duplicate {
            if !line.learnable() {
                let id = line.msg_id.clone();
                self.events.retain(|old| {
                    if old.msg_id == id {
                        let bytes = cost(old);
                        self.bytes -= bytes;
                        self.dropped += 1;
                        HELD_BYTES.fetch_sub(bytes, Ordering::AcqRel);
                        false
                    } else {
                        true
                    }
                });
                self.background.retain(|old| {
                    if old.msg_id == id {
                        let bytes = cost(old);
                        self.bytes -= bytes;
                        HELD_BYTES.fetch_sub(bytes, Ordering::AcqRel);
                        false
                    } else {
                        true
                    }
                });
                return;
            }
            // A second gateway sighting may add a real quote handle. It may
            // also classify a previously ambiguous input as a command/bot.
            if let Some(old) = self.events.iter_mut().find(|old| old.msg_id == line.msg_id) {
                if old.reply_to.is_none() && line.reply_to.is_some() {
                    let extra = line.reply_to.as_ref().map_or(0, String::len);
                    if self.bytes + extra <= RAW_BYTES
                        && HELD_BYTES
                            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                                (used + extra <= ALL_BYTES).then_some(used + extra)
                            })
                            .is_ok()
                    {
                        old.reply_to = line.reply_to.take();
                        self.bytes += extra;
                    }
                }
            }
            return;
        }
        if !line.learnable() {
            return;
        }
        line.observed_name = line.observed_name.and_then(|name| {
            super::super::memory::ObservedName::new(&name.value, name.source, name.at)
        });
        self.received += 1;
        // Do not silently truncate evidence. Oversize events cannot fit any
        // sealed request and are an explicit drop.
        if reaction(&line.text)
            || line.text.chars().count() > SOURCE_CHARS
            || cost(&line) > RAW_BYTES
        {
            self.dropped += 1;
            return;
        }
        line.quote = None;
        line.rich_summary.clear();
        let bytes = cost(&line);
        while self.bytes + bytes > RAW_BYTES && !self.background.is_empty() {
            self.remove_background_front();
        }
        while self.events.len() >= RAW_EVENTS || self.bytes + bytes > RAW_BYTES {
            self.remove_front(true);
        }
        if HELD_BYTES
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                (used + bytes <= ALL_BYTES).then_some(used + bytes)
            })
            .is_err()
        {
            self.dropped += 1;
            return;
        }
        self.bytes += bytes;
        self.events.push_back(line);
    }
    pub(crate) fn pending(&self) -> usize {
        self.events.len()
    }
    pub(crate) fn context(&self, lines: &[LogLine]) -> Vec<LogLine> {
        let Some(first) = lines.first() else {
            return Vec::new();
        };
        let Some(first_order) = self.seen.iter().position(|(id, _)| id == &first.msg_id) else {
            return Vec::new();
        };
        self.background
            .iter()
            .filter(|line| {
                line.at <= first.at
                    && first.at.saturating_sub(line.at) <= AGE
                    && self
                        .seen
                        .iter()
                        .position(|(id, _)| id == &line.msg_id)
                        .is_some_and(|order| order < first_order)
            })
            .cloned()
            .collect()
    }
    pub(crate) fn seal(&mut self, now: u64) -> Option<Vec<LogLine>> {
        self.expire(now);
        let first = self.events.front()?;
        let last = self.events.back()?;
        if self.events.len() < SEALED_EVENTS
            && now.saturating_sub(last.at) < 90
            && now.saturating_sub(first.at) < 300
        {
            return None;
        }
        let mut units = Vec::new();
        let mut considered = HashSet::new();
        for line in &self.events {
            if considered.contains(&line.msg_id) {
                continue;
            }
            // A connected set of known reply handles is one source unit.
            let mut ids = HashSet::from([line.msg_id.clone()]);
            loop {
                let before = ids.len();
                for candidate in &self.events {
                    if ids.contains(&candidate.msg_id)
                        || candidate
                            .reply_to
                            .as_ref()
                            .is_some_and(|parent| ids.contains(parent))
                    {
                        ids.insert(candidate.msg_id.clone());
                        if let Some(parent) = &candidate.reply_to {
                            if self.events.iter().any(|held| &held.msg_id == parent) {
                                ids.insert(parent.clone());
                            }
                        }
                    }
                }
                if ids.len() == before {
                    break;
                }
            }
            considered.extend(ids.iter().cloned());
            let unit: Vec<_> = self
                .events
                .iter()
                .filter(|held| ids.contains(&held.msg_id))
                .collect();
            let cost: usize = unit.iter().map(|held| held.text.chars().count()).sum();
            if unit.len() > SEALED_EVENTS || cost > SOURCE_CHARS {
                continue;
            }
            units.push((unit, cost));
        }
        // Reserve a complete useful component before a short conversational
        // prefix can consume the window. Other components keep their original
        // order and remain pending when they do not fit.
        let available: Vec<_> = self
            .events
            .iter()
            .filter(|line| {
                units
                    .iter()
                    .any(|(unit, _)| unit.iter().any(|held| held.msg_id == line.msg_id))
            })
            .cloned()
            .collect();
        let background = self.context(&available);
        let required = required(&available, &background)?;
        let reserved: HashSet<_> = units
            .iter()
            .enumerate()
            .filter(|(_, (unit, _))| unit.iter().any(|line| required.contains(&line.msg_id)))
            .map(|(index, _)| index)
            .collect();
        let mut chosen_ids = HashSet::new();
        let mut count = 0;
        let mut chars = 0;
        for index in &reserved {
            let (unit, cost) = &units[*index];
            count += unit.len();
            chars += cost;
            chosen_ids.extend(unit.iter().map(|line| line.msg_id.clone()));
        }
        if count > SEALED_EVENTS || chars > SOURCE_CHARS {
            return None;
        }
        for (index, (unit, cost)) in units.iter().enumerate() {
            if reserved.contains(&index)
                || count + unit.len() > SEALED_EVENTS
                || chars + cost > SOURCE_CHARS
            {
                continue;
            }
            count += unit.len();
            chars += cost;
            chosen_ids.extend(unit.iter().map(|line| line.msg_id.clone()));
        }
        // Preserve platform observation order after fitting complete units.
        let chosen = self
            .events
            .iter()
            .filter(|line| chosen_ids.contains(&line.msg_id))
            .cloned()
            .collect::<Vec<_>>();
        Some(chosen)
    }
    pub(crate) fn consume(&mut self, lines: &[LogLine]) {
        let ids: HashSet<_> = lines.iter().map(|line| &line.msg_id).collect();
        for line in std::mem::take(&mut self.events) {
            if ids.contains(&line.msg_id) {
                self.background.push_back(line);
            } else {
                self.events.push_back(line);
            }
        }
        self.background
            .make_contiguous()
            .sort_by_key(|line| line.at);
        let mut chars: usize = self
            .background
            .iter()
            .map(|line| line.text.chars().count())
            .sum();
        while self.background.len() > CONTEXT_EVENTS || chars > CONTEXT_CHARS {
            chars -= self
                .background
                .front()
                .map_or(0, |line| line.text.chars().count());
            self.remove_background_front();
        }
    }
}
impl Drop for Buffer {
    fn drop(&mut self) {
        HELD_BYTES.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

/// Authority identity of observations, captured before they enter the buffer.
pub(crate) fn binding_key(
    store: &crate::storage::Store,
    binding: &super::super::memory_binding::MemoryBinding,
) -> Option<String> {
    let generation = super::super::memory::community::generation(store, &binding.domain).ok()?;
    let epoch = super::storage::epoch(store).ok()?;
    Some(binding_fingerprint(binding, generation, epoch))
}

pub(super) fn binding_fingerprint(
    binding: &super::super::memory_binding::MemoryBinding,
    generation: u64,
    epoch: u64,
) -> String {
    let source_scope = match binding.source_scope {
        super::super::memory::Scope::Group(id) => (0u8, u64::from(id)),
        super::super::memory::Scope::Bilibili(id) => (1, id),
        super::super::memory::Scope::Direct => (2, 0),
    };
    crate::notify::assistant_operations::hash_json(&(
        "learning-input-v1",
        &binding.domain,
        source_scope,
        binding.link_generation,
        binding.source_binding,
        generation,
        epoch,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn line(id: u64, text: &str) -> LogLine {
        LogLine::member(
            100 + id,
            Some("member_a"),
            text,
            false,
            false,
            format!("message_{id}"),
        )
    }
    #[test]
    fn busy_window_preserves_unselected_events_and_new_arrivals() {
        let mut input = Buffer::default();
        for id in 0..171 {
            input.push(line(id, "测试术语：一次明确的定义"), 100 + id);
        }
        let sealed = input.seal(300).unwrap();
        assert_eq!(sealed.len(), 64);
        input.push(line(171, "新消息：提取期间到达"), 300);
        input.consume(&sealed);
        assert_eq!(input.pending(), 108);
        assert_eq!(input.seal(400).unwrap()[0].msg_id, "message_64");
    }
    #[test]
    fn reactions_skip_calls_but_short_definitions_and_real_pairs_survive() {
        let mut input = Buffer::default();
        for id in 0..80 {
            input.push(line(id, "哈哈哈"), 100 + id);
        }
        assert!(input.seal(400).is_none());
        input.push(line(80, "术语=示例"), 180);
        assert_eq!(input.seal(400).unwrap()[0].text, "术语=示例");
        assert!(required(&[line(1, "在哪"), line(2, "这里")], &[]).is_none());
        assert!(required(
            &[
                line(1, "在哪"),
                line(2, "这里").with_reply_to(Some("message_1".into()))
            ],
            &[]
        )
        .is_some());
    }

    #[test]
    fn short_prefix_cannot_starve_a_later_definition_or_real_reply_component() {
        for reply_pair in [false, true] {
            let mut input = Buffer::default();
            for id in 0..SEALED_EVENTS as u64 {
                let mut event = line(id, "short conversation");
                event.at = 100;
                input.push(event, 100);
            }
            let mut useful = line(64, if reply_pair { "Where?" } else { "status=ready" });
            useful.at = 100;
            input.push(useful, 100);
            if reply_pair {
                let mut reply = line(65, "Over here").with_reply_to(Some("message_64".into()));
                reply.at = 100;
                input.push(reply, 100);
            }
            let sealed = input.seal(100).unwrap();
            assert_eq!(sealed.len(), SEALED_EVENTS);
            assert!(sealed.iter().any(|event| event.msg_id == "message_64"));
            if reply_pair {
                assert_eq!(sealed.last().unwrap().msg_id, "message_65");
                assert_eq!(sealed[SEALED_EVENTS - 2].msg_id, "message_64");
                assert_eq!(
                    sealed.last().unwrap().reply_to.as_deref(),
                    Some("message_64")
                );
            }
            assert!(
                sealed
                    .iter()
                    .map(|event| event.text.chars().count())
                    .sum::<usize>()
                    <= SOURCE_CHARS
            );
            input.consume(&sealed);
            assert_eq!(input.pending(), if reply_pair { 2 } else { 1 });
            assert!(input.seal(700).is_none());
            assert_eq!(input.pending(), if reply_pair { 2 } else { 1 });
            assert!(input.seal(701).is_none());
            assert_eq!(input.pending(), 0);
        }
    }

    #[test]
    fn an_unlinked_short_window_remains_non_substantive_until_expiry() {
        let mut input = Buffer::default();
        for id in 0..65 {
            let mut event = line(id, "short conversation");
            event.at = 100;
            input.push(event, 100);
        }
        for at in [100, 200, 400, 700] {
            assert!(input.seal(at).is_none());
            assert_eq!(input.pending(), 65);
        }
        assert!(input.seal(701).is_none());
        assert_eq!(input.pending(), 0);
    }
    #[test]
    fn oversize_is_dropped_and_raw_source_exceeds_reply_transcript_cap() {
        let mut input = Buffer::default();
        input.push(line(0, &format!("定义：{}", "内容".repeat(400))), 100);
        input.push(line(1, &"内容".repeat(5000)), 101);
        assert_eq!(input.pending(), 1);
        assert_eq!(input.dropped, 1);
        assert!(input.seal(400).unwrap()[0].text.chars().count() > 400);
    }

    #[test]
    fn classification_revokes_retained_context_after_seen_identity_eviction() {
        let mut input = Buffer::default();
        let original = line(0, "术语=定义");
        input.push(original.clone(), 100);
        input.consume(std::slice::from_ref(&original));
        for index in 1..=2 * RAW_EVENTS as u64 {
            let mut command = line(index, "命令").with_operation(true);
            command.at = 101;
            input.push(command, 101);
        }
        assert!(!input.seen.iter().any(|(id, _)| id == &original.msg_id));
        assert_eq!(input.background.len(), 1);
        input.push(original.clone().with_operation(true), 102);
        assert!(input.background.is_empty());
        input.push(original, 103);
        assert_eq!(input.pending(), 0);
        assert_eq!(input.bytes, 0);
    }
}
