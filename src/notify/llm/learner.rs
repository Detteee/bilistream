pub(crate) mod diagnostics;
mod debug;
mod extract;
pub(crate) mod related;
mod review;
#[cfg(test)]
mod tests;

use std::sync::{
    atomic::{AtomicU32, Ordering},
    Arc,
};
use std::time::Duration;

use super::{complete, identities, knowledge, learning, memory, memory_binding, search, Message, Route};
use crate::notify::config::LlmConfig;
use crate::storage::Store;

pub(crate) type Current = Arc<dyn Fn() -> bool + Send + Sync>;

const MODEL_INPUT_CHARACTER_LIMIT: u32 = extract::INPUT_CHARACTER_LIMIT;
const REVIEW_INPUT_CHARACTER_LIMIT: u32 = 4000;
const WINDOW_INPUT_CHARACTER_LIMIT: u32 =
    2 * MODEL_INPUT_CHARACTER_LIMIT + REVIEW_INPUT_CHARACTER_LIMIT;
const MAX_MODEL_ATTEMPTS: u32 = 3;

fn json_response(raw: &str) -> Result<&str, &'static str> {
    if raw.len() > 32 * 1024 {
        return Err("invalid");
    }
    let trimmed = raw.trim();
    if !trimmed.starts_with("```") {
        return Ok(trimmed);
    }
    let (opening, remainder) = trimmed.split_once('\n').ok_or("invalid")?;
    if !matches!(opening.trim_end_matches('\r'), "```" | "```json") {
        return Err("invalid");
    }
    let (body, closing) = remainder.rsplit_once('\n').ok_or("invalid")?;
    if closing != "```" || body.lines().any(|line| line.trim().starts_with("```")) {
        return Err("invalid");
    }
    Ok(body.trim())
}

pub(crate) struct Request<'a> {
    pub store: Arc<Store>,
    pub memory: &'a Arc<std::sync::Mutex<memory::Memory>>,
    pub http: &'a reqwest::Client,
    pub routes: &'a [Route],
    pub search: Option<search::Search>,
    pub config: &'a LlmConfig,
    pub knowledge: knowledge::SourcePlan,
    pub binding: memory_binding::MemoryBinding,
    pub writer: String,
    pub current: Current,
    pub publication_current: Current,
    pub accounting_current: Current,
    pub window: &'a memory::ConsolidationWindow,
    pub options: &'a memory::ConsolidationOptions,
    pub related: Vec<learning::Evidence>,
}

#[derive(Clone)]
struct Session {
    store: Arc<Store>,
    guard: learning::Guard,
    binding: memory_binding::MemoryBinding,
    writer: String,
    current: Current,
    publication_current: Current,
    accounting_current: Current,
    limits: crate::notify::config::LlmLearning,
    attempts: Arc<AtomicU32>,
    searches: Arc<AtomicU32>,
    pages: Arc<AtomicU32>,
    cache_hits: Arc<AtomicU32>,
    input_chars: Arc<AtomicU32>,
    accounting: Arc<std::sync::Mutex<Option<learning::BatchDraft>>>,
    max_web_uses: u32,
    deadline: tokio::time::Instant,
    usage: crate::ai_usage::UsageContext,
    runtime_current: Option<Current>,
    identities: Arc<identities::Snapshot>,
    debug: Arc<std::sync::Mutex<debug::State>>,
}

impl Session {
    fn current(&self) -> bool {
        (self.current)()
            && self.identities.is_current(&self.store)
            && learning::retirement_epoch(&self.store)
                .is_ok_and(|epoch| epoch == self.guard.retirement_epoch)
            && memory::learning::generation(&self.store, &self.guard.domain)
                .is_ok_and(|generation| generation == self.guard.memory_generation)
            && self
                .binding
                .is_current(&self.store, self.binding.source_binding)
            && tokio::time::Instant::now() < self.deadline
            && self
                .runtime_current
                .as_ref()
                .is_none_or(|current| current())
    }

    fn writing_current(&self) -> bool {
        (self.publication_current)()
            && self.identities.is_current(&self.store)
            && learning::retirement_epoch(&self.store)
                .is_ok_and(|epoch| epoch == self.guard.retirement_epoch)
            && memory::learning::generation(&self.store, &self.guard.domain)
                .is_ok_and(|generation| generation == self.guard.memory_generation)
            && memory_binding::snapshot_for_publication(
                &self.store,
                self.binding.source_scope,
                self.binding.source_binding,
            )
            .is_ok_and(|binding| binding == self.binding)
            && self
                .runtime_current
                .as_ref()
                .is_none_or(|current| current())
    }

    fn accounting_allowed(&self) -> bool {
        (self.accounting_current)()
            && memory::learning::generation(&self.store, &self.guard.domain)
                .is_ok_and(|generation| generation == self.guard.memory_generation)
            && memory_binding::snapshot_for_publication(
                &self.store,
                self.binding.source_scope,
                self.binding.source_binding,
            )
            .is_ok_and(|binding| binding == self.binding)
    }

    fn usage(&self, received: u32, retained: u32, processed: u32) -> learning::Usage {
        learning::Usage {
            model_attempts: self.attempts.load(Ordering::Relaxed),
            search_requests: self.searches.load(Ordering::Relaxed),
            page_requests: self.pages.load(Ordering::Relaxed),
            cache_hits: self.cache_hits.load(Ordering::Relaxed),
            received,
            retained,
            processed,
            lost: received.saturating_sub(retained),
        }
    }

    fn note(&self, reason: diagnostics::Reason, count: usize) {
        diagnostics::record(
            &self.store,
            self.binding.source_scope,
            self.usage.batch_id.as_deref(),
            reason,
            count,
        );
    }

    fn documents_current(&self) -> bool {
        self.guard
            .permission_generation
            .rsplit_once(':')
            .is_some_and(|(_, expected)| {
                knowledge::replication::documents_stamp(&self.store)
                    .is_ok_and(|current| current == expected)
            })
    }

    fn admission(&self, kind: learning::AttemptKind) -> complete::AttemptAdmission {
        let session = self.clone();
        Arc::new(move || {
            let session = session.clone();
            Box::pin(async move {
                if !session.current() {
                    return false;
                }
                let counter = match kind {
                    learning::AttemptKind::Model => &session.attempts,
                    learning::AttemptKind::Search => &session.searches,
                    learning::AttemptKind::Page => &session.pages,
                    learning::AttemptKind::Batch => return false,
                };
                let max = if kind == learning::AttemptKind::Model {
                    MAX_MODEL_ATTEMPTS
                } else {
                    session.max_web_uses
                };
                if counter
                    .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |used| {
                        (used < max).then_some(used + 1)
                    })
                    .is_err()
                {
                    return false;
                }
                if kind != learning::AttemptKind::Model
                    && session.searches.load(Ordering::SeqCst)
                        + session.pages.load(Ordering::SeqCst)
                        > session.max_web_uses
                {
                    counter.fetch_sub(1, Ordering::SeqCst);
                    return false;
                }
                let saved = session.clone();
                let result = tokio::task::spawn_blocking(move || {
                    if !saved.current() {
                        return false;
                    }
                    let admitted = learning::reserve_attempt_guarded(
                        &saved.store,
                        &saved.guard,
                        &saved.limits,
                        kind,
                        crate::storage::now(),
                        &|| saved.writing_current(),
                    )
                    .is_ok();
                    if admitted {
                        let accounting = saved
                            .accounting
                            .lock()
                            .unwrap_or_else(|error| error.into_inner())
                            .clone();
                        if let Some(draft) = accounting {
                            if learning::batch(&saved.store, &draft.id).is_ok() {
                                let usage = saved.usage(
                                    draft.usage.received,
                                    draft.usage.retained,
                                    draft.usage.processed,
                                );
                                return learning::record_usage(
                                    &saved.store,
                                    &draft.id,
                                    usage,
                                    &|| saved.writing_current(),
                                )
                                .is_ok();
                            }
                        }
                    }
                    admitted
                })
                .await
                .unwrap_or(false);
                if !result {
                    counter.fetch_sub(1, Ordering::SeqCst);
                }
                result && session.current()
            })
        })
    }
}

pub(crate) async fn run(request: Request<'_>) -> Result<memory::ConsolidationCounts, &'static str> {
    if request.routes.is_empty() || !(request.current)() {
        return Err("cancelled");
    }
    let networking = request.config.learning.search_enabled && request.search.is_some();
    let deadline =
        tokio::time::Instant::now() + Duration::from_secs(if networking { 80 } else { 20 });
    let session = session(&request, deadline).await?;
    let result = tokio::time::timeout_at(deadline, execute(request, session.clone()))
        .await
        .unwrap_or(Err("timeout"));
    debug::finish(&session, result.is_ok());
    finish_usage(&session).await?;
    result
}

async fn session(
    request: &Request<'_>,
    deadline: tokio::time::Instant,
) -> Result<Session, &'static str> {
    let store = Arc::clone(&request.store);
    let binding = request.binding.clone();
    let config = request.config.learning.clone();
    let episodes = request.options.episodes;
    let members = request.options.members;
    let knowledge = request.knowledge.fingerprint();
    let (guard, identities, debug_authority) = tokio::task::spawn_blocking(move || {
        let identities = Arc::new(identities::Snapshot::read(&store)?);
        let documents = knowledge::replication::documents_stamp(&store).map_err(|_| "store")?;
        let origin = memory_binding::origin_for_scope(&store, binding.source_scope)
            .map_err(|_| "binding")?;
        let permissions = learning::hash_json(&(
            extract::POLICY_REVISION,
            config,
            episodes,
            members,
            binding.source_binding,
            &origin,
            knowledge,
            &identities.digest,
        ));
        let guard = learning::Guard {
            deletion_generation: learning::generation(&store, &binding.domain)
                .map_err(|_| "store")?,
            memory_generation: memory::learning::generation(&store, &binding.domain)
                .map_err(|_| "store")?,
            source: origin,
            permission_generation: format!("comparison1:{permissions}:{documents}"),
            domain: binding.domain,
            link_generation: binding.link_generation,
            retirement_epoch: learning::retirement_epoch(&store).map_err(|_| "store")?,
        };
        let debug_authority = matches!(binding.source_scope, memory::Scope::Bilibili(_))
            .then(|| learning::debug::authority(&store).ok())
            .flatten();
        Ok::<_, &'static str>((guard, identities, debug_authority))
    })
    .await
    .map_err(|_| "store")??;
    let debug = Arc::new(std::sync::Mutex::new(debug::State::new(request, &guard, debug_authority)));
    Ok(Session {
        store: Arc::clone(&request.store),
        guard,
        binding: request.binding.clone(),
        writer: request.writer.clone(),
        current: Arc::clone(&request.current),
        publication_current: Arc::clone(&request.publication_current),
        accounting_current: Arc::clone(&request.accounting_current),
        limits: request.config.learning.clone(),
        attempts: Arc::new(AtomicU32::new(0)),
        searches: Arc::new(AtomicU32::new(0)),
        pages: Arc::new(AtomicU32::new(0)),
        cache_hits: Arc::new(AtomicU32::new(0)),
        input_chars: Arc::new(AtomicU32::new(0)),
        accounting: Arc::new(std::sync::Mutex::new(None)),
        max_web_uses: request
            .search
            .as_ref()
            .map_or(0, |search| u32::from(search.uses.min(2))),
        deadline,
        usage: {
            let mut usage = super::usage::context(
                crate::ai_usage::Purpose::Learning,
                request.binding.source_scope,
            );
            usage.memory_domain_ref = Some(learning::hash_json(&request.binding.domain));
            usage.binding_generation = Some(request.binding.link_generation);
            usage
        },
        runtime_current: None,
        identities,
        debug,
    })
}

async fn execute(
    mut request: Request<'_>,
    mut session: Session,
) -> Result<memory::ConsolidationCounts, &'static str> {
    if !session.current() {
        return Err("cancelled");
    }
    let pending_session = session.clone();
    let retained = tokio::task::spawn_blocking(move || {
        crate::notify::bot_profile::repair_publication(&pending_session.store)
            .map_err(|_| "store")?;
        learning::retained_batches(&pending_session.store).map_err(|_| "store")
    })
    .await
    .map_err(|_| "store")??;
    let current_batch = batch_id(&request, &session.guard);
    let previous_window = retained
        .iter()
        .find(|batch| {
            batch.draft.guard.source == session.guard.source
                && batch.draft.guard.domain == session.guard.domain
                && batch.draft.cursor == request.window.captured
                && batch.draft.id == batch_id(&request, &batch.draft.guard)
        })
        .cloned();
    let already_finished = previous_window
        .as_ref()
        .is_some_and(|batch| batch.draft.guard != session.guard || !batch.unfinished());
    let mut recovered_previous = false;
    for frozen in retained
        .into_iter()
        .filter(|batch| batch.unfinished() && batch.draft.guard.source == session.guard.source)
    {
        if frozen.draft.guard != session.guard {
            let saved = session.clone();
            let id = frozen.draft.id.clone();
            tokio::task::spawn_blocking(move || {
                learning::close_workflow(&saved.store, &id, &saved.guard, &|| {
                    (saved.publication_current)()
                })
            })
            .await
            .map_err(|_| "store")?
            .map_err(|_| "store")?;
            session.note(
                if frozen
                    .draft
                    .guard
                    .permission_generation
                    .starts_with("comparison1:")
                {
                    diagnostics::Reason::ContextChanged
                } else {
                    diagnostics::Reason::LegacyComparisonMissing
                },
                1,
            );
            continue;
        }
        apply(&session, &frozen.draft.id).await?;
        recovered_previous |=
            frozen.draft.id != current_batch && frozen.draft.id != review::id(&current_batch);
    }
    if already_finished {
        let failed = previous_window
            .as_ref()
            .is_some_and(|batch| batch.usage.model_attempts > 0 && batch.usage.processed == 0);
        if let Some(batch) = previous_window.filter(|batch| !batch.usage_complete) {
            let saved = session.clone();
            tokio::task::spawn_blocking(move || {
                learning::close_workflow(&saved.store, &batch.draft.id, &saved.guard, &|| {
                    saved.accounting_allowed()
                })
            })
            .await
            .map_err(|_| "store")?
            .map_err(|_| "store")?;
        }
        return if failed {
            Err("failed")
        } else {
            Ok(memory::ConsolidationCounts::default())
        };
    }
    let mut routes = request.routes.to_vec();
    for route in &mut routes {
        route.model.max_tokens = route.model.max_tokens.clamp(768, 2048);
    }
    let saved = session.clone();
    let unfinished = tokio::task::spawn_blocking(move || {
        learning::pending(&saved.store)
            .map(|batches| {
                batches.into_iter().find(|batch| {
                    !batch.usage_complete
                        && batch.draft.guard == saved.guard
                        && batch.draft.usage.model_attempts > 0
                        && crate::storage::now().saturating_sub(batch.draft.captured_at)
                            < learning::BATCH_LIFETIME
                        && batch.draft.evidence.iter().any(|source| {
                            matches!(
                                source.source,
                                learning::Source::Projection {
                                    reviewed: false,
                                    ..
                                }
                            )
                        })
                })
            })
            .map_err(|_| "store")
    })
    .await
    .map_err(|_| "store")??;
    if let Some(batch) = unfinished {
        session.usage.batch_id = batch.draft.usage_batch_id.clone();
        let store = Arc::clone(&session.store);
        let held = batch.clone();
        let claims = tokio::task::spawn_blocking(move || review::claims(&store, &held))
            .await
            .map_err(|_| "store")??;
        session
            .attempts
            .store(batch.usage.model_attempts, Ordering::Relaxed);
        session
            .searches
            .store(batch.usage.search_requests, Ordering::Relaxed);
        session
            .pages
            .store(batch.usage.page_requests, Ordering::Relaxed);
        session
            .cache_hits
            .store(batch.usage.cache_hits, Ordering::Relaxed);
        session.input_chars.store(
            recovered_input_characters(batch.usage.model_attempts),
            Ordering::Relaxed,
        );
        *session
            .accounting
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(batch.draft.clone());
        let _flight = related::flight(
            request.memory,
            &learning::Audience::Global,
            &review::topics(&claims),
        )
        .ok_or("topic_busy")?;
        if batch.usage.model_attempts == batch.draft.usage.model_attempts {
            reconcile(
                &request,
                &session,
                &routes,
                &batch,
                claims,
                Vec::new(),
                (&[], None),
            )
            .await?;
        }
        if batch.draft.id != batch_id(&request, &session.guard) {
            return Err("recovered_previous");
        }
        return apply(&session, &batch.draft.id).await;
    }
    if recovered_previous {
        return Err("recovered_previous");
    }
    let ignored = request
        .window
        .log
        .iter()
        .filter(|line| matches!(line.speaker, super::room::Speaker::Member(_)) && !line.learnable())
        .count();
    session.note(diagnostics::Reason::IgnoredInput, ignored);
    if !request
        .window
        .log
        .iter()
        .any(super::room::LogLine::learnable)
    {
        return Ok(memory::ConsolidationCounts::default());
    }
    if let Some(runtime) = super::runtime::Runtime::from_store(&request.store) {
        let query = request
            .window
            .log
            .iter()
            .rev()
            .filter(|line| line.learnable())
            .map(|line| line.text.chars().take(128).collect::<String>())
            .find(|query| runtime.relevant(query));
        if let Some(query) = query {
            if session.current() {
                if let Ok((_, current, evidence)) = runtime.read(&query).await {
                    if session.current() && current() {
                        request.related.extend(evidence);
                        session.runtime_current = Some(current);
                    }
                }
            }
        }
    }
    if matches!(request.binding.source_scope, memory::Scope::Bilibili(_)) {
        if let Some((evidence, current)) = super::streams::learning_relay_context(&request.store) {
            request.related.extend(evidence);
            let runtime = session.runtime_current.take();
            session.runtime_current = Some(Arc::new(move || {
                current() && runtime.as_ref().is_none_or(|held| held())
            }));
        }
    }
    let query = request
        .window
        .log
        .iter()
        .rev()
        .filter(|line| line.learnable())
        .take(8)
        .map(|line| line.text.chars().take(128).collect::<String>())
        .collect::<Vec<_>>()
        .join(" ");
    if let Some((evidence, current)) =
        super::streams::Streams::learning_context(&session.identities.channels, &query)
    {
        request.related.extend(evidence);
        let runtime = session.runtime_current.take();
        session.runtime_current = Some(Arc::new(move || {
            current() && runtime.as_ref().is_none_or(|held| held())
        }));
    }
    let prepared = extract::prepare(&request, &session).await?;
    if prepared.evidence.is_empty()
        || previous_window.is_none()
            && prepared.evidence.iter().all(|evidence| {
                matches!(
                    evidence.source,
                    learning::Source::Stream { .. } | learning::Source::Runtime { .. }
                )
            })
    {
        return Ok(memory::ConsolidationCounts::default());
    }
    let topic_keys = if prepared.topics.is_empty() {
        related::topics(
            &prepared
                .evidence
                .iter()
                .map(|source| source.excerpt.as_str())
                .collect::<Vec<_>>()
                .join(" "),
        )
    } else {
        prepared.topics.clone()
    };
    let _flight = related::flight(
        request.memory,
        &learning::Audience::Community {
            domain: session.guard.domain.clone(),
        },
        &topic_keys,
    )
    .ok_or("topic_busy")?;
    let _known_public_flight = related::flight(
        request.memory,
        &learning::Audience::Global,
        &prepared.topics,
    )
    .ok_or("topic_busy")?;
    let id = batch_id(&request, &session.guard);
    let store = Arc::clone(&session.store);
    let lookup_id = id.clone();
    let existing = tokio::task::spawn_blocking(move || learning::batch(&store, &lookup_id).ok())
        .await
        .map_err(|_| "store")?;
    session.usage.batch_id = existing.as_ref().map_or_else(
        || Some(id.clone()),
        |batch| batch.draft.usage_batch_id.clone(),
    );
    let mut query = None;
    if existing
        .as_ref()
        .is_some_and(|batch| batch.usage.processed == 0 && batch.usage.model_attempts > 0)
    {
        return Err("failed");
    }
    if existing.is_none() {
        let saved = session.clone();
        tokio::task::spawn_blocking(move || {
            if !saved.current() {
                return Err("cancelled");
            }
            learning::reserve_attempt_guarded(
                &saved.store,
                &saved.guard,
                &saved.limits,
                learning::AttemptKind::Batch,
                crate::storage::now(),
                &|| saved.writing_current(),
            )
            .map_err(|_| "budget")
        })
        .await
        .map_err(|_| "store")??;
        let retained = request
            .window
            .log
            .iter()
            .filter(|line| {
                matches!(line.speaker, super::room::Speaker::Member(_))
                    && !line.notice
                    && !line.sticker
            })
            .count() as u32;
        let processed = prepared.evidence.iter().filter(|source| matches!(&source.source, learning::Source::Message { origin, .. } if origin == &session.guard.source)).count() as u32;
        let mut local = learning::BatchDraft {
            id: id.clone(),
            usage_batch_id: session.usage.batch_id.clone(),
            captured_at: request.window.now,
            guard: session.guard.clone(),
            cursor: request.window.captured,
            evidence: prepared.evidence.clone(),
            candidates: Vec::new(),
            usage: session.usage(
                request.window.received.min(u32::MAX as u64) as u32,
                retained,
                0,
            ),
        };
        *session
            .accounting
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(local.clone());
        let messages = extract::messages(&prepared, request.options);
        let raw = model(
            &session,
            request.http,
            &routes,
            &messages,
            false,
            crate::ai_usage::Stage::LocalExtract,
        )
        .await
        .map_err(|_| "relay")?;
        if !session.current() {
            return Err("cancelled");
        }
        let result = extract::parse(&raw, &prepared, request.options, &id)?;
        debug::parsed(&session, result.raw_proposals, result.candidates.len());
        for (reason, count) in &result.diagnostics {
            session.note(*reason, *count);
        }
        local.evidence = result.evidence;
        local.candidates = result.candidates;
        local.usage = session.usage(local.usage.received, retained, processed);
        freeze(&session, local.clone()).await?;
        *session
            .accounting
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(local);
        query = result.search;
    }
    let counts = apply(&session, &id).await?;
    let store = Arc::clone(&session.store);
    let lookup_id = id.clone();
    let (batch, claims, reviewed) = tokio::task::spawn_blocking(move || {
        let batch = learning::batch(&store, &lookup_id).map_err(|_| "store")?;
        let reviewed = learning::batch(&store, &review::id(&lookup_id)).ok();
        let claims = if reviewed.is_some() {
            Vec::new()
        } else {
            review::claims(&store, &batch)?
        };
        Ok::<_, &'static str>((batch, claims, reviewed))
    })
    .await
    .map_err(|_| "store")??;
    if let Some(reviewed) = reviewed {
        apply(&session, &reviewed.draft.id).await?;
        return Ok(counts);
    }
    if claims.is_empty() && query.is_none() {
        return Ok(counts);
    }
    if existing.as_ref().is_some_and(|batch| {
        batch.usage_complete || batch.usage.model_attempts > batch.draft.usage.model_attempts
    })
    {
        return Ok(counts);
    }
    let novel_topics = review::topics(&claims)
        .into_iter()
        .filter(|topic| {
            !prepared
                .topics
                .iter()
                .any(|held| held.eq_ignore_ascii_case(topic))
        })
        .collect::<Vec<_>>();
    let _public_flight =
        related::flight(request.memory, &learning::Audience::Global, &novel_topics)
            .ok_or("topic_busy")?;
    if existing.is_some() {
        session
            .attempts
            .store(batch.usage.model_attempts, Ordering::Relaxed);
        session
            .searches
            .store(batch.usage.search_requests, Ordering::Relaxed);
        session
            .pages
            .store(batch.usage.page_requests, Ordering::Relaxed);
        session
            .cache_hits
            .store(batch.usage.cache_hits, Ordering::Relaxed);
        session.input_chars.store(
            recovered_input_characters(batch.usage.model_attempts),
            Ordering::Relaxed,
        );
        *session
            .accounting
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(batch.draft.clone());
    }
    let web = if let (Some(search), Some(query)) = (request.search.as_ref(), query.as_ref()) {
        external(&request, &session, &prepared, search, query).await
    } else {
        Vec::new()
    };
    reconcile(
        &request,
        &session,
        &routes,
        &batch,
        claims,
        web,
        (&prepared.blocked, query.as_ref()),
    )
    .await?;
    Ok(counts)
}

fn batch_id(request: &Request<'_>, guard: &learning::Guard) -> String {
    let mut source_ids = request
        .window
        .log
        .iter()
        .map(|line| learning::hash_json(&(&line.msg_id, line.at)))
        .collect::<Vec<_>>();
    source_ids.push(request.window.cursor.clone());
    learning::batch_id(guard, request.window.captured, &source_ids)
}

async fn reconcile(
    request: &Request<'_>,
    session: &Session,
    routes: &[Route],
    batch: &learning::Batch,
    mut claims: Vec<review::Claim>,
    mut web: Vec<learning::Evidence>,
    comparison: (&[String], Option<&extract::Query>),
) -> Result<(), &'static str> {
    let (blocked, gap) = comparison;
    let remaining = REVIEW_INPUT_CHARACTER_LIMIT
        .min(WINDOW_INPUT_CHARACTER_LIMIT.saturating_sub(
            session.input_chars.load(Ordering::Relaxed),
        )) as usize;
    review::fit(&mut claims, &mut web, remaining, gap);
    if claims.is_empty() && web.is_empty() {
        return Ok(());
    }
    let messages = review::messages(&claims, &web, gap);
    if let Ok(raw) = model(
        session,
        request.http,
        routes,
        &messages,
        true,
        crate::ai_usage::Stage::ExternalReconcile,
    )
    .await
    {
        if session.current() {
            if let Ok((second, skipped)) = review::draft(&raw, batch, &claims, &web, blocked, gap) {
                session.note(diagnostics::Reason::ExternalGapMismatch, skipped);
                freeze(session, second.clone()).await?;
                apply(session, &second.id).await?;
                let saved = session.clone();
                tokio::task::spawn_blocking(move || {
                    learning::finish_usage(
                        &saved.store,
                        &second.id,
                        learning::Usage::default(),
                        &|| saved.writing_current(),
                    )
                })
                .await
                .map_err(|_| "store")?
                .map_err(|_| "store")?;
            }
        }
    }
    Ok(())
}

async fn finish_usage(session: &Session) -> Result<(), &'static str> {
    let draft = session
        .accounting
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    let Some(mut draft) = draft else {
        return Ok(());
    };
    draft.usage = session.usage(
        draft.usage.received,
        draft.usage.retained,
        draft.usage.processed,
    );
    let saved = session.clone();
    let debug = debug::completion(&saved);
    tokio::task::spawn_blocking(move || {
        if learning::batch(&saved.store, &draft.id).is_err() {
            if !saved.accounting_allowed() || draft.usage.model_attempts == 0 {
                return Ok(());
            }
            if !(saved.publication_current)() || !saved.documents_current() {
                diagnostics::record(
                    &saved.store,
                    saved.binding.source_scope,
                    draft.usage_batch_id.as_deref(),
                    diagnostics::Reason::ContextChanged,
                    1,
                );
            }
            return learning::finish_unapplied_with_debug(
                &saved.store,
                draft,
                &|| saved.accounting_allowed(),
                debug.as_ref(),
            )
                .map(|_| ())
                .map_err(|_| "store");
        }
        learning::finish_usage_with_debug(
            &saved.store,
            &draft.id,
            draft.usage,
            &|| (saved.accounting_current)(),
            debug.as_ref(),
        )
        .map(|_| ())
        .map_err(|_| "store")
    })
    .await
    .map_err(|_| "store")?
}

async fn freeze(session: &Session, draft: learning::BatchDraft) -> Result<(), &'static str> {
    let session = session.clone();
    tokio::task::spawn_blocking(move || {
        if !session.current() {
            return Err("cancelled");
        }
        learning::freeze_guarded(&session.store, draft, &|| session.writing_current())
            .map(|_| ())
            .map_err(|_| "store")
    })
    .await
    .map_err(|_| "store")?
}

async fn model(
    session: &Session,
    http: &reqwest::Client,
    routes: &[Route],
    messages: &[Message],
    public: bool,
    stage: crate::ai_usage::Stage,
) -> Result<String, complete::Fail> {
    use crate::ai_usage::{KnowledgeScope, Purpose, SourceCount, SourceKind};
    let mut context = session.usage.clone_for_stage(Purpose::Learning, stage);
    context.knowledge_scope = Some(if public {
        KnowledgeScope::GlobalTopics
    } else {
        KnowledgeScope::Community
    });
    let sources = vec![SourceCount {
        kind: SourceKind::Other,
        chars: messages
            .iter()
            .map(|message| message.content.chars().count() as u64)
            .sum(),
        items: messages.len() as u32,
    }];
    let chars = extract::message_chars(messages).min(u32::MAX as usize) as u32;
    let request_limit = if stage == crate::ai_usage::Stage::LocalExtract {
        MODEL_INPUT_CHARACTER_LIMIT
    } else {
        REVIEW_INPUT_CHARACTER_LIMIT
    };
    let input_chars = Arc::clone(&session.input_chars);
    let admission = session.admission(learning::AttemptKind::Model);
    let debug_session = session.clone();
    let capture = stage == crate::ai_usage::Stage::LocalExtract;
    let bounded: complete::AttemptAdmission = Arc::new(move || {
        let input_chars = Arc::clone(&input_chars);
        let admission = Arc::clone(&admission);
        let debug_session = debug_session.clone();
        Box::pin(async move {
            if chars > request_limit {
                return false;
            }
            if input_chars
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |used| {
                    (used.saturating_add(chars) <= WINDOW_INPUT_CHARACTER_LIMIT)
                        .then_some(used + chars)
                })
                .is_err()
            {
                return false;
            }
            if !admission().await {
                input_chars.fetch_sub(chars, Ordering::SeqCst);
                return false;
            }
            if capture {
                debug::admitted(&debug_session).await;
            }
            true
        })
    });
    super::usage::scope(
        context,
        sources,
        Vec::new(),
        complete::chat_learning(http, routes, messages, &|| session.current(), bounded),
    )
    .await
}

fn recovered_input_characters(attempts: u32) -> u32 {
    attempts
        .min(MAX_MODEL_ATTEMPTS)
        .saturating_mul(MODEL_INPUT_CHARACTER_LIMIT)
}

async fn apply(session: &Session, id: &str) -> Result<memory::ConsolidationCounts, &'static str> {
    let session = session.clone();
    let id = id.to_owned();
    tokio::task::spawn_blocking(move || {
        if !(session.publication_current)() {
            return Err("cancelled");
        }
        crate::notify::bot_profile::repair_publication(&session.store).map_err(|_| "store")?;
        let batch = learning::commit_guarded(&session.store, &id, &session.guard, &|| {
            session.writing_current()
        })
        .map_err(|_| "store")?;
        if !batch.complete() {
            return Err("incomplete");
        }
        let mut counts = memory::ConsolidationCounts::default();
        for (candidate, outcome) in batch.draft.candidates.iter().zip(&batch.results) {
            if !matches!(outcome, learning::StepResult::Applied { .. }) {
                continue;
            }
            match candidate.value.kind {
                learning::Kind::Episode => counts.episodes += 1,
                learning::Kind::MemberNote => counts.members += 1,
                _ => {}
            }
        }
        Ok(counts)
    })
    .await
    .map_err(|_| "store")?
}

async fn external(
    request: &Request<'_>,
    session: &Session,
    local: &extract::Prepared,
    search: &search::Search,
    query: &extract::Query,
) -> Vec<learning::Evidence> {
    if !request.config.learning.search_enabled
        || !session.current()
        || session
            .deadline
            .saturating_duration_since(tokio::time::Instant::now())
            < Duration::from_secs(25)
        || !local.topics.contains(&query.topic)
    {
        return Vec::new();
    }
    if local.evidence.iter().any(|evidence|matches!(&evidence.source,learning::Source::Runtime{subject,..} if subject.eq_ignore_ascii_case(&query.topic))) {return Vec::new();}
    let query_text = format!(
        "{} {}",
        query.topic,
        match query.purpose.as_str() {
            "meaning" => "含义 用法",
            "profile" => "官方 人物资料",
            "version" => "版本 机制",
            _ => return Vec::new(),
        }
    );
    let admission = session.admission(learning::AttemptKind::Search);
    let (hits, attempts, cache_hits) = search
        .run_admitted_measured(
            request.http,
            &query_text,
            search.uses.min(2),
            Some(&admission),
        )
        .await;
    if !session.current() {
        return Vec::new();
    }
    let Ok(hits) = hits else { return Vec::new() };
    session
        .cache_hits
        .fetch_add(u32::from(cache_hits), Ordering::Relaxed);
    let mut evidence = hits
        .iter()
        .take(4)
        .enumerate()
        .filter_map(|(index, hit)| {
            let provider = hit.sources.first()?.provider_id.clone();
            if !hit.url.starts_with("https://") {
                return None;
            }
            Some(learning::Evidence {
                id: format!("web{index}"),
                source: learning::Source::Web {
                    url: hit.url.clone(),
                    query: query_text.clone(),
                    provider,
                    page: false,
                },
                audience: learning::Audience::Global,
                public_topic: true,
                observed_at: crate::storage::now(),
                occurred_at: None,
                excerpt: format!("{} {}", hit.title, hit.snippet)
                    .chars()
                    .take(400)
                    .collect(),
            })
        })
        .collect::<Vec<_>>();
    if query.page
        && attempts.max(1) < search.uses.min(2)
        && !evidence.is_empty()
        && session
            .deadline
            .saturating_duration_since(tokio::time::Instant::now())
            >= Duration::from_secs(33)
    {
        if let Some(hit) = evidence
            .first()
            .and_then(|evidence| match &evidence.source {
                learning::Source::Web { url, .. } => hits.iter().find(|hit| &hit.url == url),
                _ => None,
            })
        {
            if session.admission(learning::AttemptKind::Page)().await {
                if let Ok(page) = search.read(request.http, &hit.url).await {
                    if session.current() {
                        let mut source = evidence[0].clone();
                        source.id = "page0".into();
                        source.excerpt = page.chars().take(400).collect();
                        if let learning::Source::Web { page, .. } = &mut source.source {
                            *page = true;
                        }
                        evidence.push(source);
                    }
                }
            }
        }
    }
    if !session.current() {
        return Vec::new();
    }
    evidence
}
