use super::*;
use crate::danmaku_bot::account::AccountSnapshot;
use crate::plugins::bilibili;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    sync::{Mutex, Weak},
    time::{Duration, Instant},
};

const DIRECTORY_TTL: Duration = Duration::from_secs(300);
const LIST_URL: &str = "https://api.live.bilibili.com/xlive/web-ucenter/v2/emoticon/GetEmoticons";
static FETCH: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
static AVAILABLE: Mutex<Option<Availability>> = Mutex::new(None);

#[derive(Clone)]
pub(super) struct Permission {
    url: String,
    sendable: bool,
    reason: String,
}
struct Availability {
    store: Weak<Store>,
    binding: (u64, u64, u64, u64, u64),
    current: Guard,
    at: Instant,
    entries: BTreeMap<String, Permission>,
}
fn binding(account: &AccountSnapshot) -> (u64, u64, u64, u64, u64) {
    (
        account.room_id,
        account.uid,
        account.generation,
        account.credential_revision,
        account.local_epoch,
    )
}
fn permissions(store: &Store, account: &AccountSnapshot) -> Option<BTreeMap<String, Permission>> {
    AVAILABLE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        .filter(|value| {
            std::ptr::eq(value.store.as_ptr(), store)
                && value.binding == binding(account)
                && value.at.elapsed() < DIRECTORY_TTL
                && (value.current)()
        })
        .map(|value| value.entries.clone())
}

/// Public Bili CDN only. HTTP catalog URLs are normalized, credentials and
/// non-default ports are rejected; the shared client does not follow redirects.
pub(super) fn image_url(raw: &str) -> Option<String> {
    if raw.len() > 1024 {
        return None;
    }
    let mut url = reqwest::Url::parse(raw).ok()?;
    #[cfg(test)]
    if url.scheme() == "http"
        && url.host_str() == Some("127.0.0.1")
        && url.username().is_empty()
        && url.password().is_none()
    {
        return Some(url.to_string());
    }
    if !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || !matches!(url.scheme(), "http" | "https")
    {
        return None;
    }
    let host = url.host_str()?.to_ascii_lowercase();
    if !(host == "hdslb.com" || host.ends_with(".hdslb.com")) {
        return None;
    }
    url.set_scheme("https").ok()?;
    url.set_fragment(None);
    Some(url.to_string())
}

pub(super) fn parse(value: &Value) -> io::Result<Vec<(Entry, Permission)>> {
    if value["code"].as_i64() != Some(0) {
        return Err(invalid("B站未返回可用表情目录"));
    }
    let packages = value
        .pointer("/data/data")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("B站表情目录格式无效"))?;
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    // The inspected native client names the room_ identifier family. Preserve
    // exact server-returned room emotes before filling remaining slots with
    // official/upower/other entries; package ordering cannot crowd them out.
    for room_first in [true, false] {
        for package in packages {
            for row in package["emoticons"].as_array().into_iter().flatten() {
                let Some(unique) = row["emoticon_unique"]
                    .as_str()
                    .filter(|value| valid_unique(value))
                else {
                    continue;
                };
                if unique.starts_with("room_") != room_first {
                    continue;
                }
                let Some(url) = row["url"].as_str().and_then(image_url) else {
                    continue;
                };
                if !seen.insert(unique) {
                    continue;
                }
                let name = clean(
                    row["emoji"]
                        .as_str()
                        .filter(|value| !value.is_empty())
                        .or_else(|| row["descript"].as_str())
                        .unwrap_or("房间表情"),
                    64,
                );
                let permission = Permission {
                    url: url.clone(),
                    sendable: row["perm"].as_u64() == Some(1),
                    reason: clean(row["unlock_show_text"].as_str().unwrap_or(""), 80),
                };
                result.push((
                    Entry {
                        emoticon_unique: unique.to_owned(),
                        name,
                        package: clean(package["pkg_name"].as_str().unwrap_or(""), 64),
                        url,
                        enabled: true,
                        content_hash: None,
                        usage: String::new(),
                        perspective: Perspective::Unknown,
                        review: false,
                        epoch: 1,
                        pending: true,
                        requested: false,
                        force: false,
                        attempts: 0,
                        retry_at: 0,
                        error: String::new(),
                    },
                    permission,
                ));
                if result.len() == MAX_ENTRIES {
                    return Ok(result);
                }
            }
        }
    }
    Ok(result)
}

pub(super) fn merge(record: &mut Record, room: u64, rows: Vec<Entry>) -> io::Result<()> {
    let mut old: BTreeMap<String, Entry> = if record.room_id == room {
        std::mem::take(&mut record.entries)
            .into_iter()
            .map(|entry| (entry.emoticon_unique.clone(), entry))
            .collect()
    } else {
        record.entries.clear();
        BTreeMap::new()
    };
    record.room_id = room;
    record.updated_at = crate::storage::now();
    for fresh in rows {
        let entry = match old.remove(&fresh.emoticon_unique) {
            Some(mut held) => {
                if held.url != fresh.url {
                    if held.content_hash.is_none() && !held.usage.is_empty() {
                        held.review = true;
                    }
                    held.url = fresh.url;
                    held.epoch = held
                        .epoch
                        .checked_add(1)
                        .ok_or_else(|| invalid("表情版本已用尽"))?;
                    held.pending = true;
                    held.force = false;
                    held.attempts = 0;
                    held.retry_at = 0;
                    held.error.clear();
                }
                held.name = fresh.name;
                held.package = fresh.package;
                held
            }
            None => fresh,
        };
        record.entries.push(entry);
    }
    Ok(())
}

pub(crate) async fn refresh(
    store: Arc<Store>,
    writer: String,
    account: AccountSnapshot,
    current: Guard,
    availability_guard: Guard,
) -> io::Result<()> {
    refresh_at(
        store,
        writer,
        account,
        current,
        availability_guard,
        LIST_URL,
    )
    .await
}

pub(super) async fn refresh_at(
    store: Arc<Store>,
    writer: String,
    account: AccountSnapshot,
    current: Guard,
    availability_guard: Guard,
    endpoint: &str,
) -> io::Result<()> {
    let _slot = FETCH
        .try_acquire()
        .map_err(|_| conflict("表情目录正在刷新"))?;
    if !current() {
        return Err(conflict("助手账号已变化"));
    }
    let client = bilibili::danmaku_http_client().map_err(io::Error::other)?;
    let mut url = reqwest::Url::parse(endpoint).map_err(|_| invalid("表情目录地址无效"))?;
    url.query_pairs_mut()
        .append_pair("platform", "pc")
        .append_pair("room_id", &account.room_id.to_string());
    let response = client
        .get(url)
        .header(
            "Cookie",
            bilibili::bili_credential_cookie(&account.credentials),
        )
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|_| invalid("读取房间表情目录失败"))?
        .error_for_status()
        .map_err(|_| invalid("读取房间表情目录失败"))?;
    let bytes = crate::plugins::http::response_bytes_limited(response, 512 * 1024)
        .await
        .map_err(|_| invalid("房间表情目录过大或下载中断"))?;
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|_| invalid("房间表情目录格式无效"))?;
    let parsed = parse(&value)?;
    if !current() {
        return Err(conflict("助手账号已变化"));
    }
    // Once the current account returned a new permission observation, retire
    // the previous one before any blocking persistence work can yield.
    {
        let mut held = AVAILABLE.lock().unwrap_or_else(|p| p.into_inner());
        if held.as_ref().is_some_and(|value| {
            std::ptr::eq(value.store.as_ptr(), store.as_ref()) && value.binding == binding(&account)
        }) {
            *held = None;
        }
    }
    let permissions = parsed
        .iter()
        .map(|(entry, permission)| (entry.emoticon_unique.clone(), permission.clone()))
        .collect();
    let entries = parsed.into_iter().map(|(entry, _)| entry).collect();
    let saved = Arc::clone(&store);
    let guard = Arc::clone(&current);
    let room = account.room_id;
    tokio::task::spawn_blocking(move || {
        mutate(&saved, &writer, guard, move |record| {
            merge(record, room, entries)
        })
    })
    .await
    .map_err(io::Error::other)??;
    if !current() {
        return Err(conflict("助手账号已变化"));
    }
    *AVAILABLE.lock().unwrap_or_else(|p| p.into_inner()) = Some(Availability {
        store: Arc::downgrade(&store),
        binding: binding(&account),
        current: availability_guard,
        at: Instant::now(),
        entries: permissions,
    });
    Ok(())
}

pub(super) fn permitted(store: &Store, account: &AccountSnapshot, entry: &Entry) -> bool {
    AVAILABLE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        .filter(|value| {
            std::ptr::eq(value.store.as_ptr(), store)
                && value.binding == binding(account)
                && value.at.elapsed() < DIRECTORY_TTL
                && (value.current)()
        })
        .and_then(|value| value.entries.get(&entry.emoticon_unique))
        .is_some_and(|permission| permission.sendable && permission.url == entry.url)
}

pub(crate) fn fresh(store: &Store, account: &AccountSnapshot) -> bool {
    AVAILABLE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        .is_some_and(|value| {
            std::ptr::eq(value.store.as_ptr(), store)
                && value.binding == binding(account)
                && value.at.elapsed() < DIRECTORY_TTL
                && (value.current)()
        })
}

pub(crate) fn view(store: &Store, account: Option<&AccountSnapshot>) -> io::Result<Value> {
    let record = load(store)?.unwrap_or_default();
    let permissions = account
        .filter(|account| account.room_id == record.room_id)
        .and_then(|account| permissions(store, account));
    let entries: Vec<Value> = record.entries.iter().map(|entry| {
        let facts = record.facts(entry.content_hash.as_deref());
        let permission = permissions.as_ref().and_then(|rows| rows.get(&entry.emoticon_unique)).filter(|permission| permission.url == entry.url);
        let state = if entry.review { "review" } else if !entry.error.is_empty() { "failed" }
            else if entry.pending { "pending" } else if !entry.usage.is_empty() { "manual" } else if facts.is_some() { "ready" } else { "pending" };
        json!({"emoticon_unique":entry.emoticon_unique,"name":entry.name,"package":entry.package,"url":entry.url,
            "enabled":entry.enabled,"sendable":permission.is_some_and(|row| row.sendable),
            "locked_reason":permission.map(|row| row.reason.as_str()).unwrap_or("当前账号权限尚未确认"),
            "state":state,"facts":facts,"usage":entry.usage,"perspective":entry.perspective,
            "content_hash":entry.content_hash,"error":entry.error})
    }).collect();
    Ok(
        json!({"room_id":record.room_id,"revision":record.stamp.revision,"updated_at":record.updated_at,
        "available":permissions.is_some(),"entries":entries}),
    )
}

#[derive(Clone)]
pub(crate) struct Native {
    pub unique: String,
    room: u64,
    url: String,
    hash: Option<String>,
    epoch: u64,
}
impl Native {
    #[cfg(test)]
    pub(crate) fn test_value(unique: &str) -> Self {
        Self {
            unique: unique.to_owned(),
            room: 77,
            url: "https://i0.hdslb.com/test.png".into(),
            hash: None,
            epoch: 0,
        }
    }

    pub(crate) fn is_current(&self, store: &Arc<Store>, account: &AccountSnapshot) -> bool {
        let Some(record) = cached(store)
            .ok()
            .flatten()
            .filter(|record| record.room_id == self.room && account.room_id == self.room)
        else {
            return false;
        };
        record.entries.iter().any(|entry| {
            entry.emoticon_unique == self.unique
                && entry.url == self.url
                && entry.content_hash == self.hash
                && entry.epoch == self.epoch
                && selectable(&record, entry)
                && permitted(store, account, entry)
        })
    }
}
#[derive(Default)]
pub(crate) struct CandidateSet {
    pub hints: Vec<String>,
    items: BTreeMap<String, Native>,
}
impl CandidateSet {
    pub(crate) fn get(&self, key: Option<&str>) -> Option<Native> {
        self.items.get(key?).cloned()
    }
}
fn selectable(record: &Record, entry: &Entry) -> bool {
    entry.enabled
        && !entry.pending
        && !entry.review
        && (!entry.usage.is_empty() || record.facts(entry.content_hash.as_deref()).is_some())
}
pub(crate) fn candidates(
    store: &Arc<Store>,
    account: &AccountSnapshot,
    text: &str,
) -> CandidateSet {
    let Some(record) = cached(store)
        .ok()
        .flatten()
        .filter(|record| record.room_id == account.room_id)
    else {
        return CandidateSet::default();
    };
    let Some(permissions) = permissions(store, account) else {
        return CandidateSet::default();
    };
    let mut rows: Vec<_> = record
        .entries
        .iter()
        .filter(|entry| {
            selectable(&record, entry)
                && permissions
                    .get(&entry.emoticon_unique)
                    .is_some_and(|permission| permission.sendable && permission.url == entry.url)
        })
        .collect();
    let words: HashSet<char> = text
        .chars()
        .filter(|c| c.is_alphanumeric())
        .take(200)
        .collect();
    rows.sort_by_key(|entry| {
        std::cmp::Reverse(
            entry
                .name
                .chars()
                .chain(entry.usage.chars())
                .chain(
                    record
                        .facts(entry.content_hash.as_deref())
                        .map(|facts| facts.suggested_usage.as_str())
                        .unwrap_or("")
                        .chars(),
                )
                .filter(|c| words.contains(c))
                .count(),
        )
    });
    let mut result = CandidateSet::default();
    let mut chars = 0;
    for (index, entry) in rows.into_iter().take(8).enumerate() {
        let key = format!("bili{index}");
        let facts = record.facts(entry.content_hash.as_deref());
        let meaning = if entry.usage.is_empty() {
            facts
                .map(|facts| {
                    format!(
                        "文字：{}；画面：{}；用途：{}；视角：{}",
                        clean(&facts.visible_text, 36),
                        clean(&facts.visual, 36),
                        clean(&facts.suggested_usage, 36),
                        facts.perspective.label()
                    )
                })
                .unwrap_or_default()
        } else {
            format!("{}；视角：{}", entry.usage, entry.perspective.label())
        };
        let hint = format!(
            "{key}（{}）：{}",
            clean(&entry.name, 24),
            clean(&meaning, 140)
        );
        chars += hint.chars().count();
        if chars > 1400 {
            break;
        }
        result.hints.push(hint);
        result.items.insert(
            key,
            Native {
                unique: entry.emoticon_unique.clone(),
                room: record.room_id,
                url: entry.url.clone(),
                hash: entry.content_hash.clone(),
                epoch: entry.epoch,
            },
        );
    }
    result
}

pub(crate) fn history(store: &Arc<Store>, room: u64, unique: &str, name: &str) -> String {
    let record = cached(store)
        .ok()
        .flatten()
        .filter(|record| record.room_id == room);
    let row = record.as_ref().and_then(|record| {
        record
            .entries
            .iter()
            .find(|row| row.emoticon_unique == unique)
    });
    let name = clean(
        row.map(|row| row.name.as_str())
            .unwrap_or(if name.is_empty() || name == unique {
                "未收录表情"
            } else {
                name
            }),
        32,
    );
    let meaning = row
        .filter(|row| !row.review && !row.pending)
        .and_then(|row| {
            if !row.usage.is_empty() {
                Some(row.usage.as_str())
            } else {
                record
                    .as_ref()?
                    .facts(row.content_hash.as_deref())
                    .map(|facts| {
                        if facts.suggested_usage.is_empty() {
                            facts.visual.as_str()
                        } else {
                            facts.suggested_usage.as_str()
                        }
                    })
            }
        })
        .map(|text| clean(text, 80))
        .unwrap_or_default();
    if meaning.is_empty() {
        format!("[房间表情：{name}]")
    } else {
        format!("[房间表情：{name}；{meaning}]")
    }
}
