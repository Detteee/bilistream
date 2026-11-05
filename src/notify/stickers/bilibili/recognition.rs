use super::*;
use crate::danmaku_bot::account::AccountSnapshot;
use crate::notify::llm::{self, complete, image_state, memory};
use std::{sync::Mutex, time::Duration};

static WORK: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
const RETRY_SECS: u64 = 3600;

pub(crate) fn working() -> bool {
    WORK.available_permits() == 0
}

pub(crate) struct RecognitionInput {
    pub store: Arc<Store>,
    pub writer: String,
    pub account: AccountSnapshot,
    pub current: Guard,
    pub http: reqwest::Client,
    pub route: complete::Route,
    pub images: image_state::Shared,
    pub memory: Arc<Mutex<memory::Memory>>,
    pub extra_limit: u32,
    pub automatic: bool,
}

fn matching<'a>(record: &'a mut Record, room: u64, expected: &Entry) -> io::Result<&'a mut Entry> {
    if record.room_id != room {
        return Err(conflict("房间已变化"));
    }
    record
        .entries
        .iter_mut()
        .find(|entry| {
            entry.emoticon_unique == expected.emoticon_unique
                && entry.epoch == expected.epoch
                && entry.url == expected.url
        })
        .ok_or_else(|| conflict("表情已更新，旧理解结果已放弃"))
}

async fn change(
    input: &RecognitionInput,
    entry: &Entry,
    operation: impl FnOnce(&mut Entry) + Send + 'static,
) -> io::Result<()> {
    let store = Arc::clone(&input.store);
    let writer = input.writer.clone();
    let guard = Arc::clone(&input.current);
    let entry = entry.clone();
    let room = input.account.room_id;
    tokio::task::spawn_blocking(move || {
        mutate(&store, &writer, guard, move |record| {
            operation(matching(record, room, &entry)?);
            Ok(())
        })
    })
    .await
    .map_err(io::Error::other)?
}

/// One sequential maintenance operation. It holds the real shared model slot,
/// releases original bytes after preparation, and never runs on chat intake.
pub(crate) async fn recognize_one(input: RecognitionInput) -> io::Result<bool> {
    let Ok(_work) = WORK.try_acquire() else {
        return Ok(false);
    };
    if !(input.current)() || input.route.wire().is_none() {
        return Ok(false);
    }
    let Some(record) = load(&input.store)?.filter(|record| record.room_id == input.account.room_id)
    else {
        return Ok(false);
    };
    let at = crate::storage::now();
    let Some(entry) = record
        .entries
        .iter()
        .find(|entry| {
            (entry.enabled || entry.requested)
                && entry.pending
                && (input.automatic || entry.requested)
                && entry.attempts < 2
                && at >= entry.retry_at
                && catalog::permitted(&input.store, &input.account, entry)
        })
        .cloned()
    else {
        return Ok(false);
    };
    let Some(_lease) = memory::Memory::begin_background(&input.memory) else {
        return Ok(false);
    };
    // Persist dispatch intent before I/O. Restart/cancellation cannot create an
    // unlimited retry loop for a broken URL or failing model.
    change(&input, &entry, move |row| {
        row.attempts += 1;
        row.retry_at = at.saturating_add(RETRY_SECS);
    })
    .await?;
    let loaded = tokio::time::timeout(
        Duration::from_secs(15),
        complete::fetch_image_bytes(&input.http, &entry.url, true),
    )
    .await
    .ok()
    .flatten();
    if !(input.current)() {
        return Ok(false);
    }
    let Some(loaded) = loaded else {
        change(&input, &entry, |row| {
            row.error = "图片下载或解码失败，可稍后重新理解".into()
        })
        .await?;
        return Ok(true);
    };
    let Some(hash) = loaded.sha256 else {
        return Ok(false);
    };
    drop(loaded.original);
    let persistent = load(&input.store)?.and_then(|record| record.facts(Some(&hash)).cloned());
    let mut facts = if entry.force {
        None
    } else {
        persistent.or_else(|| image_state::lock(&input.images).get(&hash))
    };
    if facts.is_none() {
        let admission = if entry.force {
            image_state::Recognition::begin_refresh(&input.images, &hash, input.extra_limit)
        } else {
            image_state::Recognition::begin(&input.images, &hash, Some(input.extra_limit))
        };
        let Some(admission) = admission else {
            // Budget/single-flight deferral is not a failed interpretation. No
            // model request occurred; defer the next bounded opportunity.
            change(&input, &entry, |row| {
                row.attempts = row.attempts.saturating_sub(1);
                row.error.clear();
            })
            .await?;
            return Ok(false);
        };
        if !(input.current)() {
            return Ok(false);
        }
        let response = tokio::time::timeout(
            complete::REQUEST_TIMEOUT,
            llm::visual::describe_facts(&input.http, &input.route, loaded.image),
        )
        .await;
        if !(input.current)() {
            return Ok(false);
        }
        match response {
            Ok(Ok(parsed)) => {
                admission.finish(parsed.clone());
                facts = Some(parsed);
            }
            _ => {
                change(&input, &entry, |row| {
                    row.error = "Image View 未完成理解，可稍后重试或手工填写".into()
                })
                .await?;
                return Ok(true);
            }
        }
    }
    let Some(facts) = facts else { return Ok(false) };
    let store = Arc::clone(&input.store);
    let room = input.account.room_id;
    tokio::task::spawn_blocking(move || {
        mutate(&store, &input.writer, input.current, move |record| {
            let row = matching(record, room, &entry)?;
            // A different picture cannot silently inherit an operator's old usage.
            if row.content_hash.as_ref().is_some_and(|old| old != &hash) && !row.usage.is_empty() {
                row.review = true;
            }
            row.content_hash = Some(hash.clone());
            row.pending = false;
            row.requested = false;
            row.force = false;
            row.error.clear();
            row.attempts = 0;
            row.retry_at = 0;
            record.remember(hash, facts, crate::storage::now());
            Ok(())
        })
    })
    .await
    .map_err(io::Error::other)??;
    Ok(true)
}
