use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use super::stream_item::{StreamChannel, StreamItem};

#[derive(Debug, Clone, PartialEq)]
pub(super) struct LinkedChannel {
    pub channel_id: String,
    pub youtube_id: String,
    pub name: String,
}

impl LinkedChannel {
    pub fn display(&self, items: &[StreamItem]) -> StreamChannel {
        let known = items.iter().find(|item| item.channel.id == self.youtube_id);
        StreamChannel {
            id: self.youtube_id.clone(),
            name: known
                .map(|item| &item.channel.name)
                .filter(|name| !name.is_empty())
                .unwrap_or(&self.name)
                .clone(),
            photo: known
                .and_then(|item| item.channel.photo.as_ref())
                .filter(|photo| !photo.is_empty())
                .cloned(),
        }
    }
}

#[derive(Default)]
pub(super) struct Roster {
    pub youtube: Vec<String>,
    pub twitch: Vec<LinkedChannel>,
    pub niconico: Vec<LinkedChannel>,
}

impl Roster {
    pub fn parse(value: &serde_json::Value) -> Self {
        let mut roster = Self::default();
        let mut youtube = HashSet::new();
        let mut twitch = HashSet::new();
        let mut niconico = HashSet::new();
        for row in value["channels"].as_array().into_iter().flatten() {
            let platform = |key: &str| {
                row["platforms"][key]
                    .as_str()
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
            };
            let Some(youtube_id) = platform("youtube") else {
                continue;
            };
            if youtube.insert(youtube_id) {
                roster.youtube.push(youtube_id.to_owned());
            }
            let linked = |channel_id| LinkedChannel {
                channel_id,
                youtube_id: youtube_id.to_owned(),
                name: row["name"].as_str().unwrap_or_default().to_owned(),
            };
            if let Some(login) = platform("twitch").map(str::to_ascii_lowercase) {
                if twitch.insert(login.clone()) {
                    roster.twitch.push(linked(login));
                }
            }
            if let Some(id) = platform("niconico").map(super::niconico::normalize_channel_id) {
                if !id.is_empty() && niconico.insert(id.clone()) {
                    roster.niconico.push(linked(id));
                }
            }
        }
        roster
    }
}

pub(super) fn current() -> Arc<Roster> {
    static CACHE: Mutex<Option<(u64, Arc<Roster>)>> = Mutex::new(None);
    let Ok(store) = crate::storage::global() else {
        return Arc::default();
    };
    let mut cache = CACHE.lock().unwrap_or_else(|error| error.into_inner());
    if let Some((revision, roster)) = cache.as_ref() {
        if store.revision("channels.json").ok().flatten() == Some(*revision) {
            return Arc::clone(roster);
        }
    }
    let Ok(Some(record)) = store.read("channels.json") else {
        return Arc::default();
    };
    let roster = Arc::new(Roster::parse(&record.value));
    *cache = Some((record.revision, Arc::clone(&roster)));
    roster
}

pub(super) fn asked_ids(roster: &[LinkedChannel], target: Option<&str>) -> Vec<String> {
    let mut ids: Vec<_> = roster
        .iter()
        .map(|entry| entry.channel_id.clone())
        .collect();
    if let Some(target) = target.filter(|target| !ids.iter().any(|id| id == target)) {
        ids.push(target.to_owned());
    }
    ids
}
