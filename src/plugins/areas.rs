//! Official Bilibili 分区 catalogue, fetched on demand and cached in memory.
//!
//! `areas.json` stays the operator's curated document: it drives 分区 selection
//! and title-keyword matching, and it is deliberately small. This module only
//! fills the display gap for ids the curated list never heard of, so a ranking
//! row can print the real 分区 name instead of `未知分区（N 个）`.
//!
//! One fetch covers the whole tree: `Area/getList` answers with the parent
//! groups and their children. The cache is process-local, so a restart simply
//! fetches again.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

const AREA_CATALOG_URL: &str = "https://api.live.bilibili.com/room/v1/Area/getList";
/// The catalogue is a slow-moving document; one fetch a day is plenty.
const CATALOG_TTL: Duration = Duration::from_secs(12 * 3600);
/// A failed fetch retries sooner, but not on every request.
const CATALOG_RETRY: Duration = Duration::from_secs(600);
const CATALOG_TIMEOUT: Duration = Duration::from_secs(8);
const CATALOG_MAX_BYTES: usize = 2 * 1024 * 1024;

static NAMES: OnceLock<RwLock<HashMap<u64, String>>> = OnceLock::new();
/// When the last attempt ran and whether it succeeded.
static LAST_ATTEMPT: OnceLock<Mutex<Option<(Instant, bool)>>> = OnceLock::new();
static REFRESH: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

fn names() -> &'static RwLock<HashMap<u64, String>> {
    NAMES.get_or_init(|| RwLock::new(HashMap::new()))
}

fn last_attempt() -> &'static Mutex<Option<(Instant, bool)>> {
    LAST_ATTEMPT.get_or_init(|| Mutex::new(None))
}

fn refresh_lock() -> &'static tokio::sync::Mutex<()> {
    REFRESH.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// Official id → name as last fetched; empty before the first success.
pub fn official_area_names() -> HashMap<u64, String> {
    names()
        .read()
        .map(|names| names.clone())
        .unwrap_or_default()
}

/// Curated `areas.json` names first, the official catalogue second.
///
/// Display only: area selection and keyword matching keep reading the curated
/// document through [`crate::plugins::danmaku::area_names`].
pub fn display_area_names() -> BTreeMap<u64, String> {
    let mut merged = crate::plugins::danmaku::area_names();
    for (id, name) in official_area_names() {
        merged.entry(id).or_insert(name);
    }
    merged
}

/// Fetch the catalogue when the cache is stale. Best effort: a failure keeps
/// the previous cache and only postpones the next try.
pub async fn refresh_official_area_names() -> bool {
    if !is_stale() {
        return true;
    }
    let _guard = refresh_lock().lock().await;
    if !is_stale() {
        return true;
    }
    match fetch_catalog().await {
        Ok(fetched) if !fetched.is_empty() => {
            if let Ok(mut names) = names().write() {
                *names = fetched;
            }
            record_attempt(true);
            true
        }
        Ok(_) => {
            record_attempt(false);
            false
        }
        Err(error) => {
            tracing::debug!("分区目录刷新失败：{error}");
            record_attempt(false);
            false
        }
    }
}

fn is_stale() -> bool {
    let Ok(attempt) = last_attempt().lock() else {
        return false;
    };
    match *attempt {
        None => true,
        Some((at, ok)) => {
            let age = at.elapsed();
            if ok {
                age >= CATALOG_TTL
            } else {
                age >= CATALOG_RETRY
            }
        }
    }
}

fn record_attempt(ok: bool) {
    if let Ok(mut attempt) = last_attempt().lock() {
        *attempt = Some((Instant::now(), ok));
    }
}

async fn fetch_catalog() -> Result<HashMap<u64, String>, String> {
    let client = crate::plugins::http::pooled_client(None)
        .map_err(|error| error.without_url().to_string())?;
    let response = client
        .get(format!("{AREA_CATALOG_URL}?parent_id=0"))
        .timeout(CATALOG_TIMEOUT)
        .send()
        .await
        .map_err(|error| error.without_url().to_string())?;
    if !response.status().is_success() {
        return Err(format!("分区目录返回 HTTP {}", response.status()));
    }
    let bytes = crate::plugins::http::response_bytes_limited(response, CATALOG_MAX_BYTES)
        .await
        .map_err(|error| error.to_string())?;
    let value: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|error| format!("分区目录格式无效：{error}"))?;
    if value.get("code").and_then(|code| code.as_i64()) != Some(0) {
        return Err("Bilibili 分区目录暂不可用".into());
    }
    Ok(parse_catalog(&value))
}

/// Child 分区 only, flattened to `id → name`.
///
/// `area_v2` from the room API always refers to a child id, so parent group
/// ids (娱乐, 网游, …) are deliberately not indexed: a parent name would be a
/// less specific answer to the same id range and the panel would print a
/// bucket name where the operator expects the real 分区.
fn parse_catalog(value: &serde_json::Value) -> HashMap<u64, String> {
    let mut names = HashMap::new();
    let groups = value
        .get("data")
        .and_then(|data| data.as_array())
        .into_iter()
        .flatten();
    for group in groups {
        let items = group
            .get("list")
            .and_then(|list| list.as_array())
            .into_iter()
            .flatten();
        for item in items {
            if let (Some(id), Some(name)) = (entry_id(item), entry_name(item)) {
                names.insert(id, name);
            }
        }
    }
    names
}

fn entry_id(value: &serde_json::Value) -> Option<u64> {
    value
        .get("id")
        .and_then(|id| id.as_u64().or_else(|| id.as_str()?.parse().ok()))
        .filter(|id| *id > 0)
}

fn entry_name(value: &serde_json::Value) -> Option<String> {
    value
        .get("name")
        .and_then(|name| name.as_str())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog() -> serde_json::Value {
        serde_json::json!({
            "code": 0,
            "data": [
                {
                    "id": 1,
                    "name": "娱乐",
                    "list": [
                        { "id": 145, "name": "颜值" },
                        { "id": "1013", "name": " 团播 " },
                        { "id": 0, "name": "空" },
                        { "id": 999, "name": "   " }
                    ]
                },
                {
                    "id": 2,
                    "name": "网游",
                    "list": [{ "id": 86, "name": "英雄联盟" }]
                },
                { "id": 4, "name": "手游" }
            ]
        })
    }

    #[test]
    fn parse_catalog_flattens_groups_and_skips_blank_entries() {
        let names = parse_catalog(&catalog());
        assert_eq!(names.get(&145).map(String::as_str), Some("颜值"));
        assert_eq!(names.get(&1013).map(String::as_str), Some("团播"));
        assert_eq!(names.get(&86).map(String::as_str), Some("英雄联盟"));
        assert!(!names.contains_key(&0), "an id of zero is not a 分区");
        assert!(!names.contains_key(&999), "a blank name is not a 分区");
        assert_eq!(names.len(), 3, "only child 分区 are indexed");
    }

    #[test]
    fn parent_groups_never_answer_for_a_child_id() {
        // `area_v2` is always a child id, so a parent name is never the right
        // label. The parent ids must stay out of the map entirely.
        let names = parse_catalog(&catalog());
        for parent in [1u64, 2, 4] {
            assert!(
                !names.contains_key(&parent),
                "parent {parent} is not indexed"
            );
        }
        assert_eq!(
            names.get(&145).map(String::as_str),
            Some("颜值"),
            "the child keeps its own name"
        );
    }

    #[test]
    fn display_names_prefer_the_curated_document() {
        // The curated document answers with whatever it holds; the official map
        // only fills the gaps, so this test pins the merge direction.
        let curated = crate::plugins::danmaku::area_names();
        let merged = display_area_names();
        for (id, name) in &curated {
            assert_eq!(merged.get(id), Some(name), "curated name wins for {id}");
        }
        assert!(
            merged.len() >= curated.len(),
            "the official catalogue can only add ids"
        );
    }
}
