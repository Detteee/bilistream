use std::collections::BTreeMap;

use serde::Serialize;
use unicode_normalization::UnicodeNormalization;

use crate::config::Channel;
use crate::storage::Store;

const MAX_CHANNELS: usize = 512;
const MAX_NAMES: usize = 8192;
const MAX_NAME_BYTES: usize = 256 * 1024;

#[derive(Clone)]
pub(super) struct Snapshot {
    pub revision: Option<u64>,
    pub digest: String,
    pub complete: bool,
    identities: Vec<Identity>,
}

#[derive(Clone, Serialize)]
struct Identity {
    canonical: String,
    platforms: BTreeMap<String, String>,
    names: Vec<String>,
}

pub(crate) fn normalized(value: &str) -> String {
    value.trim().nfc().flat_map(char::to_lowercase).collect()
}

fn valid_name(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 128 && !value.chars().any(char::is_control)
}

fn platforms(channel: &Channel) -> BTreeMap<String, String> {
    let mut values = BTreeMap::new();
    if let Some(id) = channel
        .platforms
        .youtube
        .as_deref()
        .map(str::trim)
        .filter(|id| crate::plugins::youtube_channel::is_channel_id(id))
    {
        values.insert("youtube".into(), id.into());
    }
    if let Some(id) = channel
        .platforms
        .twitch
        .as_deref()
        .map(str::trim)
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 25
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        })
    {
        values.insert("twitch".into(), id.to_ascii_lowercase());
    }
    if let Some(id) = channel.platforms.niconico.as_deref() {
        let id = crate::plugins::normalize_channel_id(id);
        if !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        {
            values.insert("niconico".into(), id);
        }
    }
    values
}

impl Snapshot {
    pub(super) fn read(store: &Store) -> Result<Self, &'static str> {
        let document = store.read("channels.json").map_err(|_| "store")?;
        let revision = document.as_ref().map(|document| document.revision);
        let rows = document
            .as_ref()
            .map(|document| {
                document
                    .value
                    .get("channels")
                    .and_then(|value| value.as_array())
                    .ok_or("channels")
            })
            .transpose()?
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut complete = rows.len() <= MAX_CHANNELS;
        let mut name_count = 0usize;
        let mut name_bytes = 0usize;
        let mut identities = Vec::new();
        'channels: for row in rows.iter().take(MAX_CHANNELS) {
            let names = row
                .get("aliases")
                .and_then(|value| value.as_array())
                .ok_or("channels")?;
            let canonical = row
                .get("name")
                .and_then(|value| value.as_str())
                .ok_or("channels")?;
            let niconico = row.get("niconico_name").and_then(|value| value.as_str());
            name_count = name_count
                .saturating_add(names.len())
                .saturating_add(1 + usize::from(niconico.is_some()));
            name_bytes = name_bytes
                .saturating_add(canonical.len())
                .saturating_add(niconico.map_or(0, str::len));
            if name_count > MAX_NAMES || name_bytes > MAX_NAME_BYTES {
                complete = false;
                break;
            }
            for name in names {
                name_bytes = name_bytes.saturating_add(name.as_str().ok_or("channels")?.len());
                if name_bytes > MAX_NAME_BYTES {
                    complete = false;
                    break 'channels;
                }
            }
            let channel: Channel = serde_json::from_value(row.clone()).map_err(|_| "channels")?;
            let mut names = std::iter::once(channel.name.as_str())
                .chain(channel.aliases.iter().map(String::as_str))
                .chain(channel.niconico_name.as_deref())
                .filter(|name| valid_name(name))
                .map(normalized)
                .collect::<Vec<_>>();
            names.sort();
            names.dedup();
            identities.push(Identity {
                canonical: channel.name.trim().nfc().collect(),
                platforms: platforms(&channel),
                names,
            });
        }
        identities.sort_by(|left, right| {
            left.canonical
                .cmp(&right.canonical)
                .then_with(|| left.platforms.cmp(&right.platforms))
                .then_with(|| left.names.cmp(&right.names))
        });
        let digest = crate::notify::assistant_operations::hash_json(&(1u8, complete, &identities));
        Ok(Self {
            revision,
            digest,
            complete,
            identities,
        })
    }

    pub(super) fn is_current(&self, store: &Store) -> bool {
        store
            .revision("channels.json")
            .is_ok_and(|revision| revision == self.revision)
    }

    fn canonical_identity(&self, topic: &str) -> Option<&Identity> {
        if !self.complete {
            return None;
        }
        let topic = normalized(topic);
        let mut matching = self
            .identities
            .iter()
            .filter(|identity| identity.names.iter().any(|name| name == &topic));
        let identity = matching.next()?;
        if matching.next().is_some() || identity.platforms.is_empty() {
            return None;
        }
        Some(identity)
    }

    pub(super) fn canonical_name(&self, topic: &str) -> Option<&str> {
        self.canonical_identity(topic)
            .map(|identity| identity.canonical.as_str())
    }

    pub(super) fn canonical_key(&self, topic: &str) -> Option<String> {
        let identity = self.canonical_identity(topic)?;
        ["youtube", "twitch", "niconico"]
            .into_iter()
            .find_map(|platform| {
                identity
                    .platforms
                    .get(platform)
                    .map(|id| format!("canonical:{platform}:{id}"))
            })
    }
}

pub(crate) fn contains_name(text: &str, name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    text.match_indices(name).any(|(start, matched)| {
        if !name.is_ascii() {
            return true;
        }
        let word = |character: char| character.is_ascii_alphanumeric() || character == '_';
        text[..start]
            .chars()
            .next_back()
            .is_none_or(|character| !word(character))
            && text[start + matched.len()..]
                .chars()
                .next()
                .is_none_or(|character| !word(character))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn canonical_identity_uses_only_unambiguous_configured_public_names() {
        let store = crate::notify::test_support::TestStore::new("public-identity");
        store.1.write("channels.json",json!({"channels":[
            {"name":"频道甲","aliases":["别名甲","重名"],"platforms":{"twitch":"test_a"},"riot_puuid":"private-metadata"},
            {"name":"频道乙","aliases":["重名"],"platforms":{"twitch":"test_b"}}
        ]})).unwrap();
        let snapshot = Snapshot::read(&store.1).unwrap();
        assert_eq!(snapshot.canonical_name("别名甲"), Some("频道甲"));
        assert_eq!(
            snapshot.canonical_key("频道甲").as_deref(),
            Some("canonical:twitch:test_a")
        );
        assert_eq!(snapshot.canonical_name("重名"), None);
        assert_eq!(snapshot.canonical_name("private-metadata"), None);
        assert!(!serde_json::to_string(&snapshot.identities)
            .unwrap()
            .contains("private-metadata"));
        store
            .1
            .write("channels.json", json!({"channels":null}))
            .unwrap();
        assert!(!snapshot.is_current(&store.1));
        assert!(Snapshot::read(&store.1).is_err());
    }
}
