//! Worker-owned, bounded pixel facts. No source/group text or image bytes live
//! here, and a settings reload does not replenish the extra-call allowance.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use crate::notify::stickers::understand::ImageFacts;
use tokio::time::Instant;

const FACT_LIMIT: usize = 128;
const FACT_TTL: Duration = Duration::from_secs(30 * 60);
const HOUR: Duration = Duration::from_secs(60 * 60);

pub(crate) type Shared = Arc<Mutex<ImageState>>;

#[derive(Default)]
pub(crate) struct ImageState {
    facts: HashMap<String, (Instant, ImageFacts)>,
    characters: HashMap<String, (Instant, super::characters::Observations)>,
    inflight: HashSet<String>,
    extra: VecDeque<Instant>,
}

#[derive(serde::Serialize)]
pub(crate) struct View {
    extra_used: u32,
    extra_limit: u32,
    extra_remaining: u32,
}

pub(crate) fn lock(state: &Shared) -> MutexGuard<'_, ImageState> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl ImageState {
    fn prune(&mut self, now: Instant) {
        self.facts
            .retain(|_, (at, _)| now.saturating_duration_since(*at) < FACT_TTL);
        self.characters
            .retain(|_, (at, _)| now.saturating_duration_since(*at) < FACT_TTL);
        while self
            .extra
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= HOUR)
        {
            self.extra.pop_front();
        }
    }

    pub(crate) fn view(&mut self, limit: u32) -> View {
        self.prune(Instant::now());
        let limit = limit.clamp(1, 30);
        let used = self.extra.len() as u32;
        View {
            extra_used: used,
            extra_limit: limit,
            extra_remaining: limit.saturating_sub(used),
        }
    }

    pub(crate) fn get(&mut self, hash: &str) -> Option<ImageFacts> {
        self.prune(Instant::now());
        self.facts.get(hash).map(|(_, facts)| facts.clone())
    }

    pub(crate) fn characters(&mut self, key: &str) -> Option<super::characters::Observations> {
        self.prune(Instant::now());
        self.characters
            .get(key)
            .map(|(_, observations)| observations.clone())
    }

    pub(crate) fn remember_characters(
        &mut self,
        key: String,
        observations: super::characters::Observations,
    ) {
        self.prune(Instant::now());
        if self.characters.len() >= FACT_LIMIT {
            if let Some(oldest) = self
                .characters
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(key, _)| key.clone())
            {
                self.characters.remove(&oldest);
            }
        }
        self.characters.insert(key, (Instant::now(), observations));
    }
}

/// Dropping a canceled request releases only its hash reservation. An extra
/// request already dispatched still counts, including timeout/failure.
pub(crate) struct Recognition {
    state: Shared,
    hash: String,
}

impl Recognition {
    pub(crate) fn begin(state: &Shared, hash: &str, extra_limit: Option<u32>) -> Option<Self> {
        Self::reserve(state, hash, extra_limit, false)
    }

    /// Explicit operator reanalysis keeps single-flight and the same paid-call
    /// budget, but may replace cached facts for unchanged image bytes.
    pub(crate) fn begin_refresh(state: &Shared, hash: &str, extra_limit: u32) -> Option<Self> {
        Self::reserve(state, hash, Some(extra_limit), true)
    }

    pub(crate) fn begin_context(
        state: &Shared,
        hash: &str,
        extra_limit: Option<u32>,
    ) -> Option<Self> {
        Self::reserve(state, hash, extra_limit, true)
    }

    fn reserve(
        state: &Shared,
        hash: &str,
        extra_limit: Option<u32>,
        refresh: bool,
    ) -> Option<Self> {
        let mut cache = lock(state);
        let now = Instant::now();
        cache.prune(now);
        if (!refresh && cache.facts.contains_key(hash))
            || cache.inflight.len() >= FACT_LIMIT
            || cache.inflight.contains(hash)
        {
            return None;
        }
        if let Some(limit) = extra_limit {
            if cache.extra.len() >= limit.clamp(1, 30) as usize {
                return None;
            }
            cache.extra.push_back(now);
        }
        cache.inflight.insert(hash.to_string());
        Some(Self {
            state: Arc::clone(state),
            hash: hash.to_string(),
        })
    }

    pub(crate) fn finish(&self, facts: ImageFacts) {
        let mut cache = lock(&self.state);
        if cache.facts.len() >= FACT_LIMIT {
            if let Some(oldest) = cache
                .facts
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(key, _)| key.clone())
            {
                cache.facts.remove(&oldest);
            }
        }
        cache
            .facts
            .insert(self.hash.clone(), (Instant::now(), facts));
    }
}

impl Drop for Recognition {
    fn drop(&mut self) {
        lock(&self.state).inflight.remove(&self.hash);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::stickers::understand::Perspective;

    fn facts() -> ImageFacts {
        ImageFacts {
            visible_text: "我先睡了".into(),
            visual: "困猫".into(),
            suggested_usage: "困倦".into(),
            perspective: Perspective::SelfTarget,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cancellation_releases_hash_but_failed_extra_attempts_keep_their_hourly_cost() {
        let state = Shared::default();
        let lease = Recognition::begin(&state, "one", Some(1)).unwrap();
        assert!(Recognition::begin(&state, "one", None).is_none());
        drop(lease);
        assert!(Recognition::begin(&state, "two", Some(1)).is_none());
        let normal = Recognition::begin(&state, "one", None).unwrap();
        normal.finish(facts());
        drop(normal);
        assert!(lock(&state).get("one").is_some());
        assert_eq!(lock(&state).view(1).extra_remaining, 0);
        tokio::time::advance(HOUR).await;
        assert_eq!(lock(&state).view(1).extra_used, 0);
        assert!(Recognition::begin(&state, "two", Some(1)).is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn fact_capacity_ttl_and_restart_are_bounded_without_persisting_group_input() {
        let state = Shared::default();
        for index in 0..=FACT_LIMIT {
            let lease = Recognition::begin(&state, &index.to_string(), None).unwrap();
            lease.finish(facts());
            drop(lease);
            tokio::time::advance(Duration::from_millis(1)).await;
        }
        assert_eq!(lock(&state).facts.len(), FACT_LIMIT);
        assert!(lock(&state).get("0").is_none());
        assert!(lock(&state).get("128").is_some());
        assert!(lock(&Shared::default()).get("128").is_none());
        tokio::time::advance(FACT_TTL).await;
        assert!(lock(&state).get("128").is_none());
        assert!(lock(&state).facts.is_empty());
    }
}
