//! One normalized chat boundary and bounded, ID-based outgoing observation.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Mutex,
};

const MAX_TEXT_BYTES: usize = 1600;
const MAX_ID_BYTES: usize = 128;
const MAX_PENDING: usize = 32;
const MAX_RETAINED_BYTES: usize = 32 * 1024;
const OUTCOME_TTL: u64 = 90;
const EARLY_TTL: u64 = 25;

#[derive(Clone)]
pub(crate) struct ChatEvent {
    pub room_id: u64,
    pub uid: Option<u64>,
    pub name: String,
    pub text: String,
    pub emoticon: Option<Emoticon>,
    pub message_id: Option<String>,
    pub reply_message_id: Option<String>,
    pub reply_uid: Option<u64>,
    pub at: u64,
    pub command: bool,
    pub automation: bool,
    pub automation_reply: bool,
    pub automation_generation: Option<(u64, u64)>,
    pub ambiguous_self: bool,
}

#[derive(Clone)]
pub(crate) struct Emoticon {
    pub unique: String,
    pub name: String,
}

impl ChatEvent {
    fn wire_text(&self) -> &str {
        self.emoticon
            .as_ref()
            .map(|emote| emote.unique.as_str())
            .unwrap_or(&self.text)
    }

    fn retained_bytes(&self) -> usize {
        self.text.len()
            + self.name.len()
            + MAX_ID_BYTES
            + self
                .emoticon
                .as_ref()
                .map_or(0, |emote| emote.unique.len() + emote.name.len())
    }
}

impl std::fmt::Debug for ChatEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChatEvent")
            .field("room_id", &self.room_id)
            .field("command", &self.command)
            .field("automation", &self.automation)
            .finish_non_exhaustive()
    }
}

fn bounded(text: &str, cap: usize) -> String {
    text[..text.floor_char_boundary(text.len().min(cap))].to_owned()
}

fn positive(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|uid| *uid > 0)
}

fn id(value: &Value) -> Option<String> {
    let id = value.as_str()?.trim();
    (!id.is_empty() && id.len() <= MAX_ID_BYTES).then(|| id.to_owned())
}

/// The nested authenticated identity takes precedence; missing decorative fields
/// never discard a valid viewer message. A zero/missing UID is never the owner.
pub(crate) fn parse(room_id: u64, info: &Value, at: u64) -> Option<ChatEvent> {
    let text = info.get(1)?.as_str()?.trim();
    if room_id == 0 || text.is_empty() {
        return None;
    }
    let nested = &info[0][15];
    let user = &nested["user"];
    let uid = positive(&user["uid"]).or_else(|| positive(&info[2][0]));
    let name = user["base"]["name"]
        .as_str()
        .filter(|name| !name.trim().is_empty())
        .or_else(|| info[2][1].as_str())
        .unwrap_or("");
    let extra = match &nested["extra"] {
        Value::String(raw) if raw.len() <= 16 * 1024 => {
            serde_json::from_str(raw).unwrap_or(Value::Null)
        }
        Value::Object(_) => nested["extra"].clone(),
        _ => Value::Null,
    };
    let text = bounded(text, MAX_TEXT_BYTES);
    let emoticon = (info[0][12].as_u64() == Some(1))
        .then(|| {
            let unique = info[0][13]["emoticon_unique"].as_str()?;
            if unique.is_empty() || unique.len() > 256 || unique.chars().any(char::is_control) {
                return None;
            }
            Some(Emoticon {
                unique: unique.to_owned(),
                name: bounded(&text, 128),
            })
        })
        .flatten();
    let command_text = text.replace('％', "%");
    Some(ChatEvent {
        room_id,
        uid,
        name: bounded(name.trim(), 128),
        text,
        emoticon,
        message_id: id(&extra["id_str"]),
        reply_message_id: id(&extra["reply_dmid"]).or_else(|| id(&extra["replay_dmid"])),
        reply_uid: positive(&extra["reply_mid"]),
        at,
        command: info[0][12].as_u64() != Some(1)
            && (command_text.contains("%查询") || command_text.contains("%转播")),
        automation: false,
        automation_reply: false,
        automation_generation: None,
        ambiguous_self: false,
    })
}

pub(crate) fn response_id(response: &Value) -> Option<String> {
    let extra = &response["data"]["mode_info"]["extra"];
    match extra {
        Value::String(raw) if raw.len() <= 16 * 1024 => serde_json::from_str::<Value>(raw)
            .ok()
            .and_then(|value| id(&value["id_str"])),
        Value::Object(_) => id(&extra["id_str"]),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Origin {
    Mechanical,
    Ai,
}

/// Peer-only evidence, never a send request. Credentials are intentionally absent.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Accepted {
    pub room_id: u64,
    pub uid: u64,
    pub generation: u64,
    pub credential_revision: u64,
    pub message_id: String,
    pub text: String,
    pub at: u64,
    pub origin: Origin,
}

#[derive(Clone)]
struct Flight {
    key: u64,
    room: u64,
    uid: u64,
    text: String,
    at: u64,
}
#[derive(Clone)]
struct Early {
    event: ChatEvent,
    deferred: bool,
}
#[derive(Default)]
struct Tracker {
    next: u64,
    flights: VecDeque<Flight>,
    early: VecDeque<Early>,
    accepted: VecDeque<Accepted>,
}

impl Tracker {
    fn prune(&mut self, now: u64) -> Vec<ChatEvent> {
        self.flights
            .retain(|row| now.saturating_sub(row.at) <= EARLY_TTL);
        self.accepted
            .retain(|row| now.saturating_sub(row.at) <= OUTCOME_TTL);
        let mut release = Vec::new();
        while self
            .early
            .front()
            .is_some_and(|row| now.saturating_sub(row.event.at) > EARLY_TTL)
        {
            if let Some(early) = self.early.pop_front() {
                if early.deferred {
                    release.push(early.event);
                }
            }
        }
        release
    }

    fn bytes(&self) -> usize {
        self.flights.iter().map(|row| row.text.len()).sum::<usize>()
            + self
                .accepted
                .iter()
                .map(|row| row.text.len() + row.message_id.len())
                .sum::<usize>()
            + self
                .early
                .iter()
                .map(|row| row.event.retained_bytes())
                .sum::<usize>()
    }

    fn observe(&mut self, mut event: ChatEvent, sender_uid: Option<u64>) -> Option<ChatEvent> {
        event.ambiguous_self = sender_uid.is_some() && event.uid == sender_uid;
        if let Some(row) = self
            .accepted
            .iter()
            .find(|row| matches_accepted(row, &event))
        {
            event.automation = true;
            event.automation_reply = row.origin == Origin::Ai;
            event.automation_generation = Some((row.generation, row.credential_revision));
            event.ambiguous_self = false;
            return Some(event);
        }
        // Commands are always routed immediately, including main-account manual
        // commands. A UID/text match alone never classifies automation.
        if !event.command
            && event.message_id.is_some()
            && self.early.len() < MAX_PENDING
            && self.bytes() + event.retained_bytes() <= MAX_RETAINED_BYTES
            && self.flights.iter().any(|row| {
                row.room == event.room_id
                    && Some(row.uid) == event.uid
                    && row.text == event.wire_text()
            })
        {
            self.early.push_back(Early {
                event,
                deferred: true,
            });
            None
        } else {
            // A remote mechanical sender may publish its outcome after the room
            // echo. Keep a small correlation copy while immediately recording it
            // as ambiguous; the eventual ID association reclassifies that row.
            if event.ambiguous_self
                && event.message_id.is_some()
                && self.early.len() < MAX_PENDING
                && self.bytes() + event.retained_bytes() <= MAX_RETAINED_BYTES
            {
                self.early.push_back(Early {
                    event: event.clone(),
                    deferred: false,
                });
            }
            Some(event)
        }
    }

    fn accept(&mut self, row: Accepted) -> Vec<ChatEvent> {
        if row.message_id.is_empty()
            || row.message_id.len() > MAX_ID_BYTES
            || row.text.len() > MAX_TEXT_BYTES
            || row.room_id == 0
            || row.uid == 0
        {
            return Vec::new();
        }
        let mut observed = Vec::new();
        self.early.retain(|early| {
            if matches_accepted(&row, &early.event) {
                let mut event = early.event.clone();
                event.automation = true;
                event.automation_reply = row.origin == Origin::Ai;
                event.automation_generation = Some((row.generation, row.credential_revision));
                event.ambiguous_self = false;
                observed.push(event);
                false
            } else {
                true
            }
        });
        if !self
            .accepted
            .iter()
            .any(|old| old.room_id == row.room_id && old.message_id == row.message_id)
        {
            self.accepted.push_back(row);
        }
        while self.accepted.len() > MAX_PENDING || self.bytes() > MAX_RETAINED_BYTES {
            if self.accepted.pop_front().is_none() {
                break;
            }
        }
        observed
    }
}

fn matches_accepted(row: &Accepted, event: &ChatEvent) -> bool {
    row.room_id == event.room_id
        && Some(row.uid) == event.uid
        && row.text == event.wire_text()
        && event.message_id.as_deref() == Some(row.message_id.as_str())
}

static OUTCOME_REVISION: AtomicU64 = AtomicU64::new(0);
type Observation = (u64, u64, String, u64);
static OBSERVED: Mutex<VecDeque<Observation>> = Mutex::new(VecDeque::new());
static LOCAL_OUTCOMES: Mutex<VecDeque<Accepted>> = Mutex::new(VecDeque::new());

static TRACKER: Mutex<Tracker> = Mutex::new(Tracker {
    next: 0,
    flights: VecDeque::new(),
    early: VecDeque::new(),
    accepted: VecDeque::new(),
});

fn deliver(events: Vec<ChatEvent>) {
    for event in events {
        if event.automation {
            if let (Some(uid), Some(id)) = (event.uid, event.message_id.as_deref()) {
                let mut observed = OBSERVED.lock().unwrap_or_else(|e| e.into_inner());
                if !observed.iter().any(|(room, sender, key, _)| {
                    *room == event.room_id && *sender == uid && key == id
                }) {
                    observed.push_back((event.room_id, uid, id.to_owned(), event.at));
                    while observed.len() > MAX_PENDING {
                        observed.pop_front();
                    }
                }
                drop(observed);
                crate::danmaku_bot::transport::note_observed(event.room_id, uid, id);
            }
        }
        crate::notify::bilibili::ingest(event);
    }
}

pub(crate) fn was_observed(room: u64, uid: u64, id: &str) -> bool {
    let now = crate::storage::now();
    OBSERVED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|(r, u, key, at)| {
            *r == room && *u == uid && key == id && now.saturating_sub(*at) <= OUTCOME_TTL
        })
}

pub(crate) fn is_automation(event: &ChatEvent) -> bool {
    TRACKER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .accepted
        .iter()
        .any(|row| matches_accepted(row, event))
}

pub(crate) fn observe(event: ChatEvent, sender_uid: Option<u64>) {
    let mut tracker = TRACKER.lock().unwrap_or_else(|e| e.into_inner());
    let expired = tracker.prune(crate::storage::now());
    let event = tracker.observe(event, sender_uid);
    drop(tracker);
    deliver(expired);
    if let Some(event) = event {
        deliver(vec![event]);
    }
}

pub(crate) fn begin(room: u64, uid: u64, text: &str) -> Option<u64> {
    let mut tracker = TRACKER.lock().unwrap_or_else(|e| e.into_inner());
    if tracker.flights.len() >= MAX_PENDING || tracker.bytes() + text.len() >= MAX_RETAINED_BYTES {
        return None;
    }
    tracker.next = tracker.next.wrapping_add(1);
    let key = tracker.next;
    tracker.flights.push_back(Flight {
        key,
        room,
        uid,
        text: text.to_owned(),
        at: crate::storage::now(),
    });
    Some(key)
}

pub(crate) fn finish(key: Option<u64>, accepted: Option<Accepted>) {
    if let Some(row) = accepted.as_ref() {
        let mut local = LOCAL_OUTCOMES.lock().unwrap_or_else(|e| e.into_inner());
        local.retain(|old| row.at.saturating_sub(old.at) <= OUTCOME_TTL);
        if !local
            .iter()
            .any(|old| old.room_id == row.room_id && old.message_id == row.message_id)
        {
            local.push_back(row.clone());
            while local.len() > MAX_PENDING
                || local
                    .iter()
                    .map(|v| v.text.len() + v.message_id.len())
                    .sum::<usize>()
                    > MAX_RETAINED_BYTES
            {
                local.pop_front();
            }
            OUTCOME_REVISION.fetch_add(1, Ordering::Release);
        }
    }
    let mut tracker = TRACKER.lock().unwrap_or_else(|e| e.into_inner());
    let mut released = accepted.map(|row| tracker.accept(row)).unwrap_or_default();
    tracker.flights.retain(|row| Some(row.key) != key);
    let flights = tracker.flights.clone();
    tracker.early.retain(|early| {
        if !early.deferred
            || flights.iter().any(|row| {
                row.room == early.event.room_id
                    && Some(row.uid) == early.event.uid
                    && row.text == early.event.wire_text()
            })
        {
            true
        } else {
            released.push(early.event.clone());
            false
        }
    });
    drop(tracker);
    deliver(released);
}

pub(crate) fn cancel(key: Option<u64>) {
    if let Some(key) = key {
        TRACKER
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .flights
            .retain(|flight| flight.key != key);
    }
}

pub(crate) fn tick() {
    let expired = TRACKER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .prune(crate::storage::now());
    deliver(expired);
}

pub(crate) fn outcome_revision() -> u64 {
    OUTCOME_REVISION.load(Ordering::Acquire)
}

pub(crate) fn export_outcomes() -> Vec<Accepted> {
    let now = crate::storage::now();
    LOCAL_OUTCOMES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|row| now.saturating_sub(row.at) <= OUTCOME_TTL)
        .cloned()
        .collect()
}

pub(crate) fn accept_outcomes(rows: Vec<Accepted>) {
    let now = crate::storage::now();
    let mut tracker = TRACKER.lock().unwrap_or_else(|e| e.into_inner());
    let mut release = Vec::new();
    for row in rows.into_iter().take(MAX_PENDING) {
        if row.at <= now.saturating_add(5) && now.saturating_sub(row.at) <= OUTCOME_TTL {
            release.extend(tracker.accept(row));
        }
    }
    drop(tracker);
    deliver(release);
}

#[cfg(test)]
mod tests {
    use super::*;
    fn event(id: &str, text: &str) -> ChatEvent {
        ChatEvent {
            room_id: 1,
            uid: Some(2),
            name: "观众".into(),
            text: text.into(),
            emoticon: None,
            message_id: Some(id.into()),
            reply_message_id: None,
            reply_uid: None,
            at: 10,
            command: false,
            automation: false,
            automation_reply: false,
            automation_generation: None,
            ambiguous_self: false,
        }
    }
    #[test]
    fn nested_identity_and_missing_decoration_keep_real_text() {
        let mut info = serde_json::json!([[], "消息", [7, "旧名"]]);
        info[0] = serde_json::json!([0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,{
            "user":{"uid":9,"base":{"name":"新名"}},
            "extra":"{\"id_str\":\"123\",\"reply_mid\":5}"
        }]);
        let got = parse(1, &info, 10).unwrap();
        assert_eq!(
            (
                got.uid,
                got.name.as_str(),
                got.message_id.as_deref(),
                got.reply_uid
            ),
            (Some(9), "新名", Some("123"), Some(5))
        );
        assert_eq!(
            parse(1, &serde_json::json!([[], "消息", [0, ""]]), 10)
                .unwrap()
                .uid,
            None
        );
    }
    #[test]
    fn early_echo_needs_exact_id_but_manual_commands_never_wait() {
        let mut tracker = Tracker::default();
        tracker.flights.push_back(Flight {
            key: 1,
            room: 1,
            uid: 2,
            text: "你好".into(),
            at: 10,
        });
        assert!(tracker.observe(event("sent", "你好"), Some(2)).is_none());
        let manual = tracker
            .observe(event("manual", "不同消息"), Some(2))
            .unwrap();
        assert!(!manual.automation);
        let observed = tracker.accept(Accepted {
            room_id: 1,
            uid: 2,
            generation: 1,
            credential_revision: 1,
            message_id: "sent".into(),
            text: "你好".into(),
            at: 10,
            origin: Origin::Ai,
        });
        assert_eq!(observed.len(), 1);
        assert!(observed[0].automation);
        assert!(!tracker
            .observe(event("other-id", "你好"), Some(2))
            .is_some_and(|event| event.automation));
        let mut command = event("cmd", "%查询");
        command.command = true;
        assert!(tracker.observe(command, Some(2)).is_some());
    }
    #[test]
    fn no_id_is_unconfirmed_and_retention_is_bounded() {
        let mut tracker = Tracker::default();
        let mut no_id = event("", "你好");
        no_id.message_id = None;
        let got = tracker.observe(no_id, Some(2)).unwrap();
        assert!(got.ambiguous_self && !got.automation);
        for n in 0..100 {
            tracker.accept(Accepted {
                room_id: 1,
                uid: 2,
                generation: 1,
                credential_revision: 1,
                message_id: n.to_string(),
                text: "中".repeat(300),
                at: 10,
                origin: Origin::Mechanical,
            });
        }
        assert!(tracker.accepted.len() <= MAX_PENDING && tracker.bytes() <= MAX_RETAINED_BYTES);
        tracker.prune(200);
        assert!(tracker.accepted.is_empty());
    }

    #[test]
    fn native_emote_echo_uses_unique_and_real_id_not_display_label_or_sender_alone() {
        let mut info = serde_json::json!([[], "[困猫]", [2, "观众"]]);
        info[0] = serde_json::json!([0,0,0,0,0,0,0,0,0,0,0,0,1,{"emoticon_unique":"room_exact","url":"https://i0.hdslb.com/a.png"},0,{"extra":"{\"id_str\":\"native-id\"}"}]);
        let received = parse(1, &info, 10).unwrap();
        assert_eq!(received.emoticon.as_ref().unwrap().unique, "room_exact");
        assert_eq!(received.text, "[困猫]");
        let mut tracker = Tracker::default();
        tracker.flights.push_back(Flight {
            key: 1,
            room: 1,
            uid: 2,
            text: "room_exact".into(),
            at: 10,
        });
        assert!(tracker.observe(received.clone(), Some(2)).is_none());
        let released = tracker.accept(Accepted {
            room_id: 1,
            uid: 2,
            generation: 1,
            credential_revision: 1,
            message_id: "native-id".into(),
            text: "room_exact".into(),
            at: 10,
            origin: Origin::Ai,
        });
        assert_eq!(released.len(), 1);
        assert!(released[0].automation && released[0].automation_reply);
        let mut manual = received;
        manual.message_id = Some("manual-id".into());
        assert!(!matches_accepted(
            tracker.accepted.front().unwrap(),
            &manual
        ));
    }
}
