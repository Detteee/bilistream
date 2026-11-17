//! Local observations of exact source revisions at the request and delivery
//! boundaries. These counts say nothing about whether an answer relied on a
//! source. Content replication and source-currentness never include this table.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{mpsc, Arc, Mutex, OnceLock};

use rusqlite::{params, OptionalExtension};
use serde::Serialize;
use serde_json::Value;

use super::{lineage::UseTracker, Error};
use crate::storage::Store;

const MAX_SOURCES: usize = 4096;
const MAX_EVENTS: usize = 8192;
const QUEUED_EVENTS: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Reference {
    kind: &'static str,
    id: String,
    revision: u64,
}

impl Reference {
    pub(crate) fn document(id: &str, revision: u64) -> Self {
        Self {
            kind: "document",
            id: id.into(),
            revision,
        }
    }

    pub(crate) fn learned(id: &str, revision: u64) -> Self {
        Self {
            kind: "learned",
            id: id.into(),
            revision,
        }
    }
}

/// A complete selected unit and its source handles. The text stays in RAM and
/// is compared with the final serialized request, including tool fallbacks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Unit {
    pub text: String,
    pub references: Vec<Reference>,
}

impl Unit {
    fn included(&self, body: &Value) -> bool {
        let text = self.text.trim();
        if text.is_empty() {
            return false;
        }
        if contains_text(body, text) {
            return true;
        }
        let normalized = super::super::search::normalize_evidence(text);
        !normalized.trim().is_empty() && contains_text(body, &normalized)
    }
}

fn contains_text(value: &Value, text: &str) -> bool {
    match value {
        Value::String(value) => value.contains(text),
        Value::Array(values) => values.iter().any(|value| contains_text(value, text)),
        Value::Object(values) => values
            .iter()
            .filter(|(key, _)| {
                matches!(
                    key.as_str(),
                    "messages" | "input" | "system" | "content" | "text" | "output" | "tool_result"
                )
            })
            .any(|(_, value)| contains_text(value, text)),
        _ => false,
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub(crate) struct Counts {
    pub model_requests: u64,
    pub delivered_replies: u64,
}

/// One generated response. All physical attempts share the tracker; only the
/// successful text-producing request supplies delivery associations.
#[derive(Clone)]
pub(crate) struct Capture {
    store: Arc<Store>,
    tracker: UseTracker,
    operation: String,
    successful: Arc<Mutex<BTreeSet<Reference>>>,
    delivered: Arc<Mutex<BTreeSet<String>>>,
}

impl std::fmt::Debug for Capture {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ReferenceCapture")
    }
}

impl Capture {
    pub(crate) fn new(store: Arc<Store>, tracker: UseTracker) -> Self {
        let operation = crate::ai_usage::UsageContext::new(
            crate::ai_usage::Purpose::Other,
            crate::ai_usage::Scene::Background,
            None,
        )
        .operation_id;
        Self {
            store,
            tracker,
            operation,
            successful: Default::default(),
            delivered: Default::default(),
        }
    }

    pub(crate) fn activity(
        &self,
    ) -> std::io::Result<crate::notify::assistant_transition::activity::Activity> {
        crate::notify::assistant_transition::activity::enter(&self.store)
    }

    /// Called only after a platform reports acceptance. Each destination counts
    /// once even when a reply has several chunks or a sender callback repeats.
    pub(crate) fn delivered(&self, destination: &str) {
        let destination = crate::notify::assistant_operations::hash_json(&destination);
        let mut delivered = self
            .delivered
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if delivered.contains(&destination) {
            return;
        }
        let references = self
            .successful
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        if references.is_empty() {
            return;
        }
        let event = format!("delivery:{}:{destination}", self.operation);
        if enqueue(Arc::clone(&self.store), event, references, false) {
            delivered.insert(destination);
        }
    }
}

tokio::task_local! { static CURRENT: Capture; }

pub(crate) async fn scope<T>(capture: Capture, future: impl std::future::Future<Output = T>) -> T {
    CURRENT.scope(capture, future).await
}

pub(crate) struct Request {
    capture: Capture,
    references: BTreeSet<Reference>,
}

impl Request {
    pub(crate) fn completed(self) {
        *self
            .capture
            .successful
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = self.references;
    }
}

/// Same synchronous boundary as ai_usage::Attempt::begin, immediately before
/// executing the built HTTP request. A timeout/unknown response is still an
/// attempted inclusion, but it never adds a successful delivery association.
pub(crate) fn dispatched(body: &Value, attempt: (u64, u64)) -> Option<Request> {
    let capture = CURRENT.try_with(Clone::clone).ok()?;
    let references: BTreeSet<_> = capture
        .tracker
        .reference_units()
        .into_iter()
        .filter(|unit| unit.included(body))
        .flat_map(|unit| unit.references)
        .collect();
    let event = format!("request:{:x}:{}", attempt.0, attempt.1);
    enqueue(Arc::clone(&capture.store), event, references.clone(), true);
    Some(Request {
        capture,
        references,
    })
}

struct Observation {
    store: Arc<Store>,
    event: String,
    references: BTreeSet<Reference>,
    request: bool,
}

enum Work {
    Observe(Observation),
    #[cfg(test)]
    Flush(tokio::sync::oneshot::Sender<()>),
}

fn queue() -> Option<&'static mpsc::SyncSender<Work>> {
    static QUEUE: OnceLock<Option<mpsc::SyncSender<Work>>> = OnceLock::new();
    QUEUE
        .get_or_init(|| {
            let (sender, receiver) = mpsc::sync_channel::<Work>(QUEUED_EVENTS);
            std::thread::Builder::new()
                .name("reference-observations".into())
                .spawn(move || {
                    while let Ok(work) = receiver.recv() {
                        match work {
                            Work::Observe(observation) => {
                                if record(
                                    &observation.store,
                                    &observation.event,
                                    &observation.references,
                                    observation.request,
                                )
                                .is_err()
                                {
                                    tracing::debug!(
                                        "assistant reference observation write unavailable"
                                    );
                                }
                            }
                            #[cfg(test)]
                            Work::Flush(done) => {
                                let _ = done.send(());
                            }
                        }
                    }
                })
                .ok()?;
            Some(sender)
        })
        .as_ref()
}

fn enqueue(
    store: Arc<Store>,
    event: String,
    references: BTreeSet<Reference>,
    request: bool,
) -> bool {
    if references.is_empty() {
        return true;
    }
    let queued = queue().is_some_and(|queue| {
        queue
            .try_send(Work::Observe(Observation {
                store,
                event,
                references,
                request,
            }))
            .is_ok()
    });
    if !queued {
        tracing::debug!("assistant reference observation queue unavailable");
    }
    queued
}

/// Deterministic fixture barrier; production dispatch and delivery never wait
/// for observational disk writes or an occupied queue.
#[cfg(test)]
pub(crate) async fn flush() {
    let Some(queue) = queue().cloned() else {
        return;
    };
    let (done, ready) = tokio::sync::oneshot::channel();
    tokio::task::spawn_blocking(move || queue.send(Work::Flush(done)))
        .await
        .unwrap()
        .unwrap();
    ready.await.unwrap();
}

fn record(
    store: &Store,
    event: &str,
    references: &BTreeSet<Reference>,
    request: bool,
) -> Result<(), Error> {
    if references.is_empty() {
        return Ok(());
    }
    let mut conn = super::open(store)?;
    let tx = conn.transaction().map_err(Error::Db)?;
    tx.execute_batch("CREATE TABLE IF NOT EXISTS assistant_reference_counts (
        kind TEXT NOT NULL,id TEXT NOT NULL,revision INTEGER NOT NULL,
        model_requests INTEGER NOT NULL DEFAULT 0,delivered_replies INTEGER NOT NULL DEFAULT 0,
        observed_at INTEGER NOT NULL,PRIMARY KEY(kind,id,revision));
        CREATE TABLE IF NOT EXISTS assistant_reference_events (id TEXT PRIMARY KEY,observed_at INTEGER NOT NULL);")
        .map_err(Error::Db)?;
    let at = crate::storage::now().min(i64::MAX as u64);
    if tx
        .execute(
            "INSERT OR IGNORE INTO assistant_reference_events(id,observed_at) VALUES(?1,?2)",
            params![event, at],
        )
        .map_err(Error::Db)?
        == 0
    {
        return Ok(());
    }
    for reference in references {
        tx.execute("INSERT INTO assistant_reference_counts(kind,id,revision,model_requests,delivered_replies,observed_at)
            VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(kind,id,revision) DO UPDATE SET
            model_requests=MIN(model_requests,9223372036854775807-excluded.model_requests)+excluded.model_requests,
            delivered_replies=MIN(delivered_replies,9223372036854775807-excluded.delivered_replies)+excluded.delivered_replies,
            observed_at=MAX(observed_at,excluded.observed_at)",
            params![reference.kind,reference.id,reference.revision,u64::from(request),u64::from(!request),at]).map_err(Error::Db)?;
    }
    tx.execute("DELETE FROM assistant_reference_counts WHERE rowid IN (SELECT rowid FROM assistant_reference_counts ORDER BY observed_at DESC,rowid DESC LIMIT -1 OFFSET ?1)",[MAX_SOURCES]).map_err(Error::Db)?;
    tx.execute("DELETE FROM assistant_reference_events WHERE rowid IN (SELECT rowid FROM assistant_reference_events ORDER BY observed_at DESC,rowid DESC LIMIT -1 OFFSET ?1)",[MAX_EVENTS]).map_err(Error::Db)?;
    tx.commit().map_err(Error::Db)
}

/// The bounded local observation window. Reading a panel does not create tables
/// or change source metadata, digests, receipts, or counters.
pub(crate) fn snapshot(store: &Store) -> Result<BTreeMap<(String, String, u64), Counts>, Error> {
    let conn = super::open(store)?;
    let exists: Option<u8> = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='assistant_reference_counts'",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(Error::Db)?;
    if exists.is_none() {
        return Ok(BTreeMap::new());
    }
    let mut statement=conn.prepare("SELECT kind,id,revision,model_requests,delivered_replies FROM assistant_reference_counts ORDER BY observed_at DESC,rowid DESC LIMIT ?1").map_err(Error::Db)?;
    let rows = statement
        .query_map([MAX_SOURCES], |row| {
            Ok((
                (row.get(0)?, row.get(1)?, row.get(2)?),
                Counts {
                    model_requests: row.get(3)?,
                    delivered_replies: row.get(4)?,
                },
            ))
        })
        .map_err(Error::Db)?;
    rows.collect::<Result<_, _>>().map_err(Error::Db)
}

#[cfg(test)]
pub(crate) async fn successful_fixture(store: Arc<Store>) -> Capture {
    let tracker = UseTracker::default();
    tracker.adopt_reference_units(&[Unit {
        text: "完整测试资料".into(),
        references: vec![Reference::document("fixture_document", 1)],
    }]);
    let capture = Capture::new(store, tracker);
    let attempt = crate::ai_usage::Attempt::begin(
        crate::ai_usage::UsageContext::new(
            crate::ai_usage::Purpose::Caption,
            crate::ai_usage::Scene::Background,
            None,
        ),
        crate::ai_usage::ModelSnapshot::new(
            "fixture",
            "fixture",
            crate::ai_usage::Protocol::ChatCompletions,
            1024,
        ),
        Default::default(),
    );
    scope(capture.clone(), async {
        dispatched(
            &serde_json::json!({"messages":[{"role":"system","content":"完整测试资料"}]}),
            attempt.key(),
        )
        .unwrap()
        .completed()
    })
    .await;
    attempt.finish(crate::ai_usage::Outcome::Success, Some(200));
    flush().await;
    capture
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_preview_and_selection_do_not_create_observations() {
        let store = crate::notify::test_support::TestStore::new("reference-preview-pure");
        let meta = super::super::create_document(
            &store.1,
            super::super::DocDraft {
                title: "活动说明".into(),
                filename: "activity.md".into(),
                body: "测试活动周六举行，雨天延期。".into(),
                scope: super::super::Scope::all(),
                kind: super::super::DocKind::Document,
            },
        )
        .unwrap();
        let source = super::super::SourcePlan::default();
        let before = super::super::replication::receipt(&store.1).unwrap();
        assert!(!source
            .reference_preview(&store.1, "测试活动", None, false)
            .unwrap()
            .selected
            .is_empty());
        assert!(!source
            .reply_measured(&store.1, "测试活动", None, vec![])
            .lines
            .is_empty());
        assert!(snapshot(&store.1).unwrap().is_empty());
        assert_eq!(
            super::super::replication::receipt(&store.1).unwrap(),
            before
        );
        assert_eq!(
            source.rows(&store.1)[0]["reference_counts"]["model_requests"],
            0
        );
        assert_eq!(meta.revision, 1);
    }
}
