//! Background proposals from the independent bounded observation buffer.

use super::*;
use crate::notify::llm::memory::{self, ConsolidationCounts, ConsolidationWindow};

const MAX_CONSOLIDATING: usize = 2;

struct Flight {
    book: Arc<std::sync::Mutex<ParticipationBook>>,
    group: String,
    window: Option<ConsolidationWindow>,
}

impl Flight {
    fn finish(&mut self, result: Result<ConsolidationCounts, &'static str>) {
        if let Some(window) = self.window.take() {
            self.book
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .finish_consolidation(&self.group, &window, result, now_secs().max(window.now));
        }
    }
}

impl Drop for Flight {
    fn drop(&mut self) {
        self.finish(Err("cancelled"));
    }
}

impl Worker {
    pub(super) fn maybe_consolidate(&self, now: u64) {
        if !self.control_baseline {
            return;
        }
        let Some(permit) = self.owner_permit.as_ref().map(authority::Permit::assistant) else {
            return;
        };
        if !permit.is_current() {
            return;
        }
        let cfg = &self.cfg.llm;
        if !self.cfg.enabled || !cfg.enabled || !self.gateway_owner {
            return;
        }
        for entry in &self.roster.groups {
            let Some((local_id, _)) = self.roster.assistant_target(&entry.openid) else {
                continue;
            };
            if !cfg.learning_enabled(local_id) {
                continue;
            }
            let Some(admission) = memory::Memory::begin_consolidation(&self.llm_memory) else {
                break;
            };
            let learning_binding = super::super::llm::memory_binding::snapshot(
                &self.store,
                memory::Scope::Group(local_id),
                (0, 0, 0, 0),
            )
            .ok()
            .and_then(|binding| {
                super::super::llm::learner::input::binding_key(&self.store, &binding)
            });
            let window = {
                let mut book = self
                    .participation
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                if book.consolidating() >= MAX_CONSOLIDATING {
                    break;
                }
                book.bind_learning(&entry.openid, learning_binding, now);
                book.take_consolidation(&entry.openid, now)
            };
            let Some(window) = window else {
                continue;
            };
            let mut flight = Flight {
                book: Arc::clone(&self.participation),
                group: entry.openid.clone(),
                window: Some(window),
            };
            let store = Arc::clone(&self.store);
            let http = self.http.clone();
            let routes = super::super::llm::plan_routes(cfg, &self.llm_providers).reply;
            let permit = permit.clone();
            let settings_reader = Arc::clone(&self.settings);
            let config = cfg.clone();
            let search = super::super::llm::search::Search::new(&cfg.search, &self.llm_search_keys);
            tokio::spawn(async move {
                let _admission = admission;
                let Some(window) = flight.window.as_ref() else {
                    return;
                };
                let result = if routes.is_empty() {
                    Err("no_route")
                } else {
                    let binding = super::super::llm::memory_binding::snapshot(
                        &store,
                        memory::Scope::Group(local_id),
                        (0, 0, 0, 0),
                    );
                    match binding {
                        Ok(binding) => {
                            let expected = config.clone();
                            let expected_knowledge =
                                super::super::llm::knowledge::SourcePlan::of(&config).fingerprint();
                            let reader = Arc::clone(&settings_reader);
                            let captured = permit.clone();
                            let current: super::super::llm::learner::Current =
                                Arc::new(move || {
                                    captured.is_current()
                                        && reader.load().is_ok_and(|settings| {
                                            settings.config.0.enabled
                                                && settings.config.0.llm.enabled
                                                && settings.config.0.llm.learning_enabled(local_id)
                                                && settings.config.0.llm.learning
                                                    == expected.learning
                                                && super::super::llm::knowledge::SourcePlan::of(
                                                    &settings.config.0.llm,
                                                )
                                                .fingerprint()
                                                    == expected_knowledge
                                        })
                                });
                            let expected = config.clone();
                            let expected_knowledge =
                                super::super::llm::knowledge::SourcePlan::of(&config).fingerprint();
                            let reader = Arc::clone(&settings_reader);
                            let accounting_permit = permit.clone();
                            let accounting_current: super::super::llm::learner::Current =
                                Arc::new(move || accounting_permit.publication_current());
                            let publication_current: super::super::llm::learner::Current =
                                Arc::new(move || {
                                    permit.publication_current()
                                        && permit.assistant_current_during_publication()
                                        && reader.load().is_ok_and(|settings| {
                                            settings.config.0.enabled
                                                && settings.config.0.llm.enabled
                                                && settings.config.0.llm.learning_enabled(local_id)
                                                && settings.config.0.llm.learning
                                                    == expected.learning
                                                && super::super::llm::knowledge::SourcePlan::of(
                                                    &settings.config.0.llm,
                                                )
                                                .fingerprint()
                                                    == expected_knowledge
                                        })
                                });
                            super::super::llm::learner::run(super::super::llm::learner::Request {
                                store,
                                http: &http,
                                routes: &routes,
                                search,
                                config: &config,
                                knowledge: super::super::llm::knowledge::SourcePlan::of(&config),
                                binding,
                                current,
                                publication_current,
                                accounting_current,
                                window,
                            })
                            .await
                        }
                        Err(_) => Err("binding"),
                    }
                };
                match result {
                    Ok(counts) => {
                        tracing::debug!(local_id, proposed = counts.proposed, "群记忆整理已完成")
                    }
                    Err(reason) => {
                        tracing::debug!(local_id, reason, "群记忆整理未完成，十分钟后再试")
                    }
                }
                flight.finish(result);
            });
        }
    }
}
