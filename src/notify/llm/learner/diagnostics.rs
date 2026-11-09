use std::collections::VecDeque;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use crate::notify::llm::memory::Scope;
use crate::storage::Store;

#[derive(Clone, Copy, Debug, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Reason {
    Covered,
    PendingRepeated,
    IgnoredInput,
    MetadataInsufficient,
    ComparisonLimited,
    ComparisonUnavailable,
    ConflictPending,
    ContextChanged,
    LegacyComparisonMissing,
    ExternalGapMismatch,
    ScopedOverlap,
}

#[derive(Clone, serde::Serialize)]
pub(crate) struct Diagnostic {
    at: u64,
    scope: String,
    batch_id: Option<String>,
    reason: Reason,
    count: u32,
}

type History = VecDeque<(Weak<Store>, Diagnostic)>;

fn history() -> &'static Mutex<History> {
    static HISTORY: OnceLock<Mutex<History>> = OnceLock::new();
    HISTORY.get_or_init(|| Mutex::new(VecDeque::new()))
}

pub(super) fn record(
    store: &Arc<Store>,
    scope: Scope,
    batch_id: Option<&str>,
    reason: Reason,
    count: usize,
) {
    if count == 0 {
        return;
    }
    let scope = match scope {
        Scope::Group(id) => format!("qq_group:{id}"),
        Scope::Bilibili(id) => format!("bili_room:{id}"),
        Scope::Direct => "direct".into(),
    };
    let mut history = history().lock().unwrap_or_else(|error| error.into_inner());
    history.retain(|(store, _)| store.strong_count() > 0);
    while history.len() >= 32 {
        history.pop_front();
    }
    history.push_back((
        Arc::downgrade(store),
        Diagnostic {
            at: crate::storage::now(),
            scope,
            batch_id: batch_id.map(str::to_owned),
            reason,
            count: count.min(u32::MAX as usize) as u32,
        },
    ));
}

pub(crate) fn status(store: &Arc<Store>) -> Vec<Diagnostic> {
    let mut history = history().lock().unwrap_or_else(|error| error.into_inner());
    history.retain(|(store, _)| store.strong_count() > 0);
    history
        .iter()
        .rev()
        .filter(|(held, _)| held.ptr_eq(&Arc::downgrade(store)))
        .map(|(_, diagnostic)| diagnostic.clone())
        .collect()
}
