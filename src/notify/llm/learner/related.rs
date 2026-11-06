use std::collections::{BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};

use super::{learning, memory, memory_binding};
use crate::notify::llm::room::{LogLine, Speaker};
use crate::storage::Store;

const MAX_REFERENCES: usize = 512;
const MAX_TOPICS: usize = 128;
const MAX_BYTES: usize = 128 * 1024;
const LIFETIME: u64 = 30 * 60;
pub(crate) type Reader = Arc<dyn Fn(&[String]) -> Vec<LogLine> + Send + Sync>;

#[derive(Clone)]
pub(crate) struct Registration {
    pub binding: memory_binding::MemoryBinding,
    pub origin: learning::Origin,
    pub message_id: String,
    pub at: u64,
    pub topics: Vec<String>,
}

#[derive(Clone)]
struct Reference {
    value: Registration,
    reader: Reader,
    bytes: usize,
}

#[derive(Default)]
pub(crate) struct Index {
    references: VecDeque<Reference>,
    bytes: usize,
    flights: BTreeSet<String>,
}

pub(crate) fn message_generation(message_id: &str) -> Option<u64> {
    if let Some(local) = message_id.strip_prefix("local:") {
        let (epoch, sequence) = local.split_once(':')?;
        if epoch.len() != 16 || sequence.parse::<u64>().ok()? == 0 {
            return None;
        }
        return u64::from_str_radix(epoch, 16)
            .ok()
            .filter(|epoch| *epoch > 0);
    }
    (!message_id.is_empty()).then_some(1)
}

pub(super) struct Flight {
    memory: std::sync::Weak<Mutex<memory::Memory>>,
    keys: Vec<String>,
}

impl Drop for Flight {
    fn drop(&mut self) {
        if let Some(memory) = self.memory.upgrade() {
            let mut held = memory::lock(&memory);
            for key in &self.keys {
                held.related.flights.remove(key);
            }
        }
    }
}

pub(super) fn flight(
    memory: &Arc<Mutex<memory::Memory>>,
    audience: &learning::Audience,
    topics: &[String],
) -> Option<Flight> {
    let keys = topics
        .iter()
        .take(8)
        .map(|topic| learning::hash_json(&(audience, topic.to_lowercase())))
        .collect::<Vec<_>>();
    let mut held = memory::lock(memory);
    if keys.iter().any(|key| held.related.flights.contains(key)) {
        return None;
    }
    held.related.flights.extend(keys.iter().cloned());
    Some(Flight {
        memory: Arc::downgrade(memory),
        keys,
    })
}

pub(crate) fn topics(text: &str) -> Vec<String> {
    let normalized = text.to_lowercase();
    let mut split = String::new();
    let mut last_cjk = None;
    for character in normalized.chars() {
        let cjk = matches!(character as u32,0x3400..=0x9fff|0x3040..=0x30ff|0xac00..=0xd7af);
        if character.is_alphanumeric() && last_cjk.is_some_and(|held| held != cjk) {
            split.push(' ');
        }
        split.push(character);
        last_cjk = character.is_alphanumeric().then_some(cjk);
    }
    let mut keys = split
        .split(|character: char| {
            !character.is_alphanumeric() && character != '_' && character != '-'
        })
        .filter(|word| word.chars().count() >= 2)
        .take(8)
        .map(|word| word.chars().take(32).collect::<String>())
        .collect::<Vec<_>>();
    keys.retain(|key| {
        !matches!(
            key.as_str(),
            "游戏"
                | "主播"
                | "赛季"
                | "联动"
                | "哈哈"
                | "昨天"
                | "今天"
                | "什么"
                | "this"
                | "that"
        )
    });
    keys.sort();
    keys.dedup();
    keys
}

pub(crate) fn register(
    memory: &Arc<Mutex<memory::Memory>>,
    mut registration: Registration,
    reader: Reader,
) {
    if message_generation(&registration.message_id).is_none()
        || registration.message_id.len() > 256
        || registration.topics.is_empty()
    {
        return;
    }
    registration
        .topics
        .retain(|topic| !topic.is_empty() && topic.len() <= 128);
    registration.topics.truncate(8);
    let bytes = registration.message_id.len()
        + registration.topics.iter().map(String::len).sum::<usize>()
        + serde_json::to_vec(&registration.origin).map_or(0, |value| value.len())
        + serde_json::to_vec(&registration.binding.domain).map_or(0, |value| value.len())
        + 256;
    let mut held = memory::lock(memory);
    let index = &mut held.related;
    if let Some(position) = index.references.iter().position(|reference| {
        reference.value.origin == registration.origin
            && reference.value.message_id == registration.message_id
    }) {
        if let Some(removed) = index.references.remove(position) {
            index.bytes = index.bytes.saturating_sub(removed.bytes);
        }
    }
    let at = registration.at;
    index.references.push_back(Reference {
        value: registration,
        reader,
        bytes,
    });
    index.bytes += bytes;
    loop {
        let keys = index
            .references
            .iter()
            .flat_map(|reference| reference.value.topics.iter())
            .collect::<BTreeSet<_>>()
            .len();
        if index.references.len() <= MAX_REFERENCES
            && index.bytes <= MAX_BYTES
            && keys <= MAX_TOPICS
            && index
                .references
                .front()
                .is_none_or(|reference| at.saturating_sub(reference.value.at) <= LIFETIME)
        {
            break;
        }
        let Some(removed) = index.references.pop_front() else {
            break;
        };
        index.bytes = index.bytes.saturating_sub(removed.bytes);
    }
}

pub(crate) fn select(
    store: &Store,
    memory: &Arc<Mutex<memory::Memory>>,
    binding: &memory_binding::MemoryBinding,
    origin: &learning::Origin,
    topics: &[String],
    at: u64,
) -> Vec<learning::Evidence> {
    if topics.is_empty() || !binding.is_current(store, binding.source_binding) {
        return Vec::new();
    }
    let selected = {
        let held = memory::lock(memory);
        held.related
            .references
            .iter()
            .rev()
            .filter(|reference| {
                reference.value.binding.domain == binding.domain
                    && &reference.value.origin != origin
                    && at.saturating_sub(reference.value.at) <= LIFETIME
                    && reference
                        .value
                        .topics
                        .iter()
                        .any(|topic| topics.iter().any(|wanted| wanted == topic))
            })
            .take(8)
            .cloned()
            .collect::<Vec<_>>()
    };
    let mut evidence = Vec::new();
    for reference in selected {
        if !reference
            .value
            .binding
            .is_current(store, reference.value.binding.source_binding)
        {
            continue;
        }
        let lines = (reference.reader)(std::slice::from_ref(&reference.value.message_id));
        if !reference
            .value
            .binding
            .is_current(store, reference.value.binding.source_binding)
        {
            continue;
        }
        let Some(line) = lines.into_iter().find(|line| {
            line.msg_id == reference.value.message_id
                && line.at == reference.value.at
                && matches!(line.speaker, Speaker::Member(_))
                && !line.notice
                && !line.addressed
                && line.quote.is_none()
                && line.rich_summary.is_empty()
                && line
                    .observed_name
                    .as_ref()
                    .is_none_or(|name| name.value.is_empty() || !line.text.contains(&name.value))
        }) else {
            continue;
        };
        evidence.push(learning::Evidence {
            id: format!("related{}", evidence.len()),
            source: learning::Source::Message {
                origin: reference.value.origin,
                generation: message_generation(&line.msg_id).unwrap_or(0),
                message_id: line.msg_id,
                speaker_key: None,
            },
            audience: learning::Audience::Community {
                domain: binding.domain.clone(),
            },
            public_topic: false,
            observed_at: line.at.max(1),
            occurred_at: None,
            excerpt: line.text.chars().take(400).collect(),
        });
    }
    if !binding.is_current(store, binding.source_binding) {
        return Vec::new();
    }
    evidence
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_is_bounded_without_retaining_message_bodies() {
        let memory = Arc::new(Mutex::new(memory::Memory::default()));
        let binding = memory_binding::MemoryBinding {
            domain: learning::Domain::BiliRoom { room_id: 12 },
            source_scope: memory::Scope::Bilibili(12),
            source_binding: (1, 1, 1, 0),
            link_generation: 0,
        };
        let reader: Reader = Arc::new(|_| Vec::new());
        for index in 0..1200 {
            register(
                &memory,
                Registration {
                    binding: binding.clone(),
                    origin: learning::Origin::BiliRoom {
                        room_id: 12,
                        binding: "stable".into(),
                    },
                    message_id: format!("id{index}"),
                    at: 1000,
                    topics: vec![format!("topic{index}")],
                },
                Arc::clone(&reader),
            );
        }
        let held = memory::lock(&memory);
        assert!(held.related.references.len() <= 128);
        assert!(held.related.bytes <= MAX_BYTES);
        assert_eq!(
            held.related.references.back().unwrap().value.message_id,
            "id1199"
        );
        assert!(held
            .related
            .references
            .iter()
            .all(|reference| reference.value.at == 1000));
    }

    #[test]
    fn local_references_require_an_exact_source_lifetime() {
        assert_eq!(message_generation("local:00000000000000ab:1"), Some(171));
        assert_eq!(message_generation("local:00000000000000ac:1"), Some(172));
        for invalid in [
            "",
            "local:1",
            "local:ab:1",
            "local:0000000000000000:1",
            "local:00000000000000ab:0",
        ] {
            assert_eq!(message_generation(invalid), None, "{invalid}");
        }
        assert_eq!(message_generation("platform-message"), Some(1));
    }

    #[test]
    fn topic_flight_is_scoped_and_released_without_consuming_later_input() {
        let memory = Arc::new(Mutex::new(memory::Memory::default()));
        let first = learning::Audience::Community {
            domain: learning::Domain::BiliRoom { room_id: 1 },
        };
        let other = learning::Audience::Community {
            domain: learning::Domain::BiliRoom { room_id: 2 },
        };
        let topics = topics("APEX");
        let held = flight(&memory, &first, &topics).unwrap();
        assert!(flight(&memory, &first, &topics).is_none());
        assert!(flight(&memory, &other, &topics).is_some());
        assert!(flight(&memory, &learning::Audience::Global, &topics).is_some());
        drop(held);
        assert!(flight(&memory, &first, &topics).is_some());
    }
}
