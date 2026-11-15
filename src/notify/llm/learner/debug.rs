use super::*;
use learning::debug::{Capture, CapturedRow, Completion, Counts, Row, Token};

#[derive(Default)]
pub(super) struct State {
    capture: Option<Capture>,
    token: Option<Token>,
    parsed: Option<(u32, u32)>,
    completion: Option<Completion>,
    #[cfg(test)]
    pub(in super::super) after_insert: Option<Box<dyn FnOnce() + Send>>,
}

impl State {
    pub(super) fn new(
        request: &Request<'_>,
        guard: &learning::Guard,
        authority: Option<learning::debug::Authority>,
    ) -> Self {
        if !matches!(request.binding.source_scope, memory::Scope::Bilibili(_)) {
            return Self::default();
        }
        let Some(authority) = authority else {
            return Self::default();
        };
        let mut speakers = std::collections::BTreeMap::new();
        let retained = request
            .window
            .log
            .iter()
            .filter(|line| matches!(line.speaker, super::super::room::Speaker::Member(_)))
            .count();
        let mut rows = Vec::new();
        for line in &request.window.log[request.window.log.len().saturating_sub(40)..] {
            let super::super::room::Speaker::Member(tag) = line.speaker else {
                continue;
            };
            let next = speakers.len() + 1;
            let speaker = speakers
                .entry(tag)
                .or_insert_with(|| format!("speaker{next}"));
            let label = format!("m{}", rows.len() + 1);
            rows.push(CapturedRow {
                row: Row {
                    label: label.clone(),
                    speaker: speaker.clone(),
                    at: line.at,
                    text: line.text.clone(),
                    model_text: None,
                    stage: "retained".into(),
                    selected: false,
                },
                source: learning::Evidence {
                    id: label,
                    source: learning::Source::Message {
                        origin: guard.source.clone(),
                        generation: related::message_generation(&line.msg_id).unwrap_or(0),
                        message_id: line.msg_id.clone(),
                        speaker_key: None,
                    },
                    audience: learning::Audience::Community {
                        domain: guard.domain.clone(),
                    },
                    public_topic: false,
                    observed_at: line.at.max(1),
                    occurred_at: None,
                    excerpt: String::new(),
                },
                notice: line.notice,
                sticker: line.sticker,
                operational: line.operational,
            });
        }
        Self {
            capture: Some(Capture {
                guard: guard.clone(),
                source_binding: request.binding.source_binding,
                authority,
                counts: Counts {
                    received: request.window.received.min(usize::MAX as u64) as usize,
                    retained,
                    ..Counts::default()
                },
                omitted_rows: retained.saturating_sub(rows.len()),
                rows,
                supporting: Vec::new(),
            }),
            ..Self::default()
        }
    }
}

fn matching(row: &CapturedRow, message_id: &str) -> bool {
    matches!(&row.source.source, learning::Source::Message { message_id: held, .. } if held == message_id)
}

pub(super) fn suffix(session: &Session, log: &[super::super::room::LogLine]) {
    let mut state = session
        .debug
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let Some(capture) = &mut state.capture else {
        return;
    };
    capture.counts.suffix = log
        .iter()
        .filter(|line| matches!(line.speaker, super::super::room::Speaker::Member(_)))
        .count();
    capture.counts.eligible = log.iter().filter(|line| line.learnable()).count();
    for row in &mut capture.rows {
        row.row.stage = match log.iter().find(|line| matching(row, &line.msg_id)) {
            None => "suffix_omitted",
            Some(line) if !line.learnable() => "ineligible",
            Some(_) => "preparation_limited",
        }
        .into();
    }
}

pub(super) fn generation_revoked(session: &Session, message_id: &str) {
    let mut state = session
        .debug
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if let Some(capture) = &mut state.capture {
        for row in &mut capture.rows {
            if matching(row, message_id) {
                row.row.stage = "generation_revoked".into();
            }
        }
    }
}

pub(super) fn prepared(session: &Session, prepared: &extract::Prepared) {
    let mut state = session
        .debug
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let Some(capture) = &mut state.capture else {
        return;
    };
    for row in &mut capture.rows {
        if prepared
            .evidence
            .iter()
            .any(|source| source.source_id() == row.source.source_id())
        {
            row.row.stage = "fit_omitted".into();
            capture.counts.prepared += 1;
        }
    }
    let mut supporting = prepared.evidence.clone();
    supporting.extend(prepared.inherited.values().flatten().cloned());
    for source in &mut supporting {
        source.excerpt.clear();
    }
    capture.supporting = supporting;
}

pub(super) fn fitted(
    session: &Session,
    prepared: &extract::Prepared,
    options: &memory::ConsolidationOptions,
) {
    let mut state = session
        .debug
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let Some(capture) = &mut state.capture else {
        return;
    };
    capture.counts.request_chars = extract::message_chars(&extract::messages(prepared, options));
    for row in &mut capture.rows {
        let selected = prepared
            .evidence
            .iter()
            .find(|source| source.source_id() == row.source.source_id());
        row.row.selected = selected.is_some();
        if let Some(source) = selected {
            row.row.model_text = (source.excerpt != row.row.text).then(|| source.excerpt.clone());
            row.row.stage = "selected".into();
            capture.counts.selected += 1;
        }
    }
}

pub(super) fn parsed(session: &Session, raw: u32, accepted: usize) {
    session
        .debug
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .parsed = Some((raw, accepted.min(u32::MAX as usize) as u32));
}

pub(super) async fn admitted(session: &Session) {
    let capture = session
        .debug
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .capture
        .take();
    let (Some(capture), Some(id)) = (capture, session.usage.batch_id.clone()) else {
        return;
    };
    let saved = session.clone();
    let _ = tokio::task::spawn_blocking(move || {
        let token = learning::debug::insert(&saved.store, &id, &saved.writer, capture, &|| {
            saved.current() && saved.writing_current()
        })
        .ok()
        .flatten();
        let Some(token) = token else { return };
        #[cfg(test)]
        let hook = saved
            .debug
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .after_insert
            .take();
        #[cfg(test)]
        if let Some(hook) = hook {
            hook();
        }
        let completion = {
            let mut state = saved
                .debug
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if state.completion.is_none() {
                state.token = Some(token.clone());
            }
            state.completion.clone()
        };
        // An admitted blocking insert can outlive execute's timeout. Only this
        // late arrival needs a separate, zero-wait completion; normal completion
        // shares the already-required accounting transaction.
        if let Some(completion) = completion {
            learning::debug::complete_late(&saved.store, &token, &completion);
        }
    })
    .await;
}

pub(super) fn finish(session: &Session, succeeded: bool) {
    let mut state = session
        .debug
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    state.completion = Some(Completion {
        outcome: if !succeeded {
            "error"
        } else if state.parsed.is_some_and(|(_, accepted)| accepted > 0) {
            "succeeded"
        } else {
            "zero"
        },
        raw_proposals: state.parsed.map(|(raw, _)| raw),
        accepted_proposals: state.parsed.map(|(_, accepted)| accepted),
    });
}

pub(super) fn completion(session: &Session) -> Option<(Token, Completion)> {
    let state = session
        .debug
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    Some((state.token.clone()?, state.completion.clone()?))
}
