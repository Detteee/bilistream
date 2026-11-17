//! In-process work drains before conversion. The installation Store also holds
//! its existing process lock, so an older process cannot share this directory.
use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use crate::storage::Store;

#[derive(Clone)]
pub(crate) struct Activity {
    _lease: Arc<()>,
}

fn active() -> &'static Mutex<HashMap<PathBuf, Weak<()>>> {
    static ACTIVE: OnceLock<Mutex<HashMap<PathBuf, Weak<()>>>> = OnceLock::new();
    ACTIVE.get_or_init(Default::default)
}

/// Check the durable fence while registering work. A converter sees either an
/// existing live lease or a fenced admission; it cannot miss both.
pub(crate) fn enter(store: &Store) -> io::Result<Activity> {
    let mut active = active()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if super::pending(store)? {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "assistant_transition_pending",
        ));
    }
    if crate::notify::bot_profile::load(store)?.is_none() {
        crate::notify::bot_profile::active_schema(store)?;
    }
    active.retain(|_, entry| entry.strong_count() > 0);
    let entry = active.entry(store.data_dir().to_owned()).or_default();
    let lease = entry.upgrade().unwrap_or_else(|| Arc::new(()));
    *entry = Arc::downgrade(&lease);
    Ok(Activity { _lease: lease })
}

pub(crate) fn quiescent(store: &Store) -> bool {
    let active = active()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    super::pending(store).unwrap_or(false)
        && active
            .get(store.data_dir())
            .is_none_or(|entry| entry.strong_count() == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_work_and_its_finalizer_must_drain_before_conversion() {
        let store = crate::notify::test_support::TestStore::new("transition-work-drain");
        let work = enter(&store.1).unwrap();
        let finalizer = work.clone();
        // An actual reviewed predecessor plan installs the durable fence.
        let receipt = crate::notify::llm::knowledge::replication::receipt(&store.1).unwrap();
        crate::notify::bot_profile::publish_text(&store.1, &receipt).unwrap();
        super::super::tests::predecessor_documents(&store.1);
        let plan = super::super::prepare(&store.1).unwrap();
        super::super::begin(&store.1, &plan, Arc::new(|| true)).unwrap();
        assert!(enter(&store.1).is_err());
        assert!(!quiescent(&store.1));
        drop(work);
        assert!(!quiescent(&store.1));
        drop(finalizer);
        assert!(quiescent(&store.1));
    }
}
