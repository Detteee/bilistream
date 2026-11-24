use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::mpsc;

use super::{Fail, Protocol, Reply};
use crate::events::{Bus, Event, EventKind};

#[derive(Clone)]
pub(crate) struct Batch(Arc<Mutex<BatchState>>);

struct BatchState {
    limit: usize,
    admitted: usize,
    denied: usize,
    cases: BTreeMap<String, Snapshot>,
}

#[derive(Clone)]
pub(crate) struct Probe {
    batch: Batch,
    case_id: String,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Request {
    pub protocol: Protocol,
    pub body: Value,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Response {
    Text { text: String },
    Tools { calls: Vec<ToolCall> },
    Invalid { reason: String },
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct ObservedReply {
    pub request_index: usize,
    pub response: Response,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Snapshot {
    pub case_id: String,
    pub limit: usize,
    pub admitted: usize,
    pub denied: usize,
    pub requests: Vec<Request>,
    pub replies: Vec<ObservedReply>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct BudgetSnapshot {
    pub limit: usize,
    pub admitted: usize,
    pub denied: usize,
    pub cases: BTreeMap<String, CaseBudget>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct CaseBudget {
    pub limit: usize,
    pub admitted: usize,
    pub denied: usize,
}

tokio::task_local! {
    static ACTIVE: Probe;
}

impl Batch {
    pub(crate) fn new(limit: usize) -> Self {
        Self(Arc::new(Mutex::new(BatchState {
            limit,
            admitted: 0,
            denied: 0,
            cases: BTreeMap::new(),
        })))
    }

    pub(crate) fn case(&self, case_id: &str, limit: usize) -> Result<Probe, &'static str> {
        if case_id.is_empty()
            || case_id.len() > 128
            || !case_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        {
            return Err("invalid_probe_case");
        }
        let mut state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if state.cases.contains_key(case_id) {
            return Err("duplicate_probe_case");
        }
        state.cases.insert(
            case_id.into(),
            Snapshot {
                case_id: case_id.into(),
                limit,
                admitted: 0,
                denied: 0,
                requests: Vec::new(),
                replies: Vec::new(),
            },
        );
        drop(state);
        Ok(Probe {
            batch: self.clone(),
            case_id: case_id.into(),
        })
    }

    fn reserve(&self, case_id: &str) -> bool {
        let mut state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let allowed = state.admitted < state.limit
            && state
                .cases
                .get(case_id)
                .is_some_and(|case| case.admitted < case.limit);
        if allowed {
            state.admitted += 1;
            state.cases.get_mut(case_id).unwrap().admitted += 1;
        } else {
            state.denied = state.denied.saturating_add(1);
            if let Some(case) = state.cases.get_mut(case_id) {
                case.denied = case.denied.saturating_add(1);
            }
        }
        allowed
    }

    pub(crate) fn snapshot(&self) -> BudgetSnapshot {
        let state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        BudgetSnapshot {
            limit: state.limit,
            admitted: state.admitted,
            denied: state.denied,
            cases: state
                .cases
                .iter()
                .map(|(id, case)| {
                    (
                        id.clone(),
                        CaseBudget {
                            limit: case.limit,
                            admitted: case.admitted,
                            denied: case.denied,
                        },
                    )
                })
                .collect(),
        }
    }
}

impl Probe {
    pub(crate) fn scope<Output>(
        &self,
        future: impl Future<Output = Output>,
    ) -> impl Future<Output = Output> {
        ACTIVE.scope(self.clone(), Box::pin(future))
    }

    pub(crate) fn snapshot(&self) -> Snapshot {
        self.batch
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .cases[&self.case_id]
            .clone()
    }
}

pub(crate) fn usage_bus() -> (Arc<Bus>, mpsc::Receiver<Arc<Event>>) {
    let bus = Arc::new(Bus::new());
    let receiver = bus.register("flow-probe-usage", 64, |kind| {
        matches!(
            kind,
            EventKind::AiUsageStarted(_) | EventKind::AiUsageFinished(_)
        )
    });
    bus.seal();
    (bus, receiver)
}

pub(crate) fn usage_report(receiver: &mut mpsc::Receiver<Arc<Event>>, expected: usize) -> Value {
    let mut starts = Vec::new();
    let mut attempts = Vec::new();
    while let Ok(event) = receiver.try_recv() {
        match &event.kind {
            EventKind::AiUsageStarted(started) => {
                starts.push((started.meter_boot, started.sequence));
            }
            EventKind::AiUsageFinished(finished) => attempts.push((**finished).clone()),
            _ => {}
        }
    }
    let paired = attempts
        .iter()
        .all(|attempt| starts.contains(&(attempt.started.meter_boot, attempt.started.sequence)));
    json!({
        "state": if expected == 0 && starts.is_empty() && attempts.is_empty() { "no_attempts" }
            else if starts.len() == expected && attempts.len() == expected && paired { "complete" }
            else if attempts.is_empty() { "missing" } else { "partial" },
        "started": starts.len(),
        "receipts_complete": !attempts.is_empty() && attempts.iter().all(|attempt| attempt.usage.state == crate::ai_usage::UsageState::Complete),
        "attempts": attempts,
    })
}

pub(super) fn record_request(protocol: Protocol, body: &Value) -> Result<(), Fail> {
    let Ok(probe) = ACTIVE.try_with(Clone::clone) else {
        return Ok(());
    };
    if !probe.batch.reserve(&probe.case_id) {
        return Err(Fail::NoRoute);
    }
    let mut state = probe
        .batch
        .0
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    state
        .cases
        .get_mut(&probe.case_id)
        .unwrap()
        .requests
        .push(Request {
            protocol,
            body: body.clone(),
        });
    Ok(())
}

pub(super) fn record_reply(reply: &Result<Reply, Fail>) {
    let Ok(probe) = ACTIVE.try_with(Clone::clone) else {
        return;
    };
    let response = match reply {
        Ok(Reply::Text(text)) => Response::Text { text: text.clone() },
        Ok(Reply::Tools(turn)) => Response::Tools {
            calls: turn
                .calls
                .iter()
                .map(|call| ToolCall {
                    id: call.id.clone(),
                    name: call.name().to_owned(),
                    arguments: call.arguments_value(),
                })
                .collect(),
        },
        Err(fail) => Response::Invalid {
            reason: format!("{fail:?}"),
        },
    };
    let mut state = probe
        .batch
        .0
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let case = state.cases.get_mut(&probe.case_id).unwrap();
    if let Some(request_index) = case.requests.len().checked_sub(1) {
        case.replies.push(ObservedReply {
            request_index,
            response,
        });
    }
}
