mod context;
mod normalize;

pub use context::{
    CaptureState, ContextSnapshot, Omission, OmissionKind, RequestShape, SourceCount, SourceKind,
};
pub use normalize::{NormalizedUsage, TotalSource, UsageIssue, UsageState};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const HANDLE_COLUMNS: usize = 128;
const MODEL_COLUMNS: usize = 192;
static METER_BOOT: OnceLock<u64> = OnceLock::new();
static ATTEMPT_SEQUENCE: AtomicU64 = AtomicU64::new(0);
static OPERATION_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Purpose {
    Reply,
    Judge,
    Memory,
    Learning,
    Vision,
    ImagePlan,
    ImageGeneration,
    Caption,
    Probe,
    #[default]
    Other,
}

pub const INSTRUMENTED_PURPOSES: [Purpose; 9] = [
    Purpose::Reply,
    Purpose::Judge,
    Purpose::Learning,
    Purpose::Vision,
    Purpose::ImagePlan,
    Purpose::ImageGeneration,
    Purpose::Caption,
    Purpose::Probe,
    Purpose::Other,
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scene {
    QqGroup,
    QqDirect,
    BiliRoom,
    CrossChannel,
    #[default]
    Background,
    Admin,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Initial,
    ToolContinuation,
    Fallback,
    ImageFacts,
    LiveView,
    VideoView,
    LocalExtract,
    ExternalReconcile,
    Consolidation,
    Judge,
    Probe,
    #[default]
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeScope {
    GlobalTopics,
    Community,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageContext {
    pub purpose: Purpose,
    pub scene: Scene,
    pub scope_ref: Option<String>,
    pub operation_id: String,
    pub origin_purpose: Purpose,
    pub batch_id: Option<String>,
    pub memory_domain_ref: Option<String>,
    pub binding_generation: Option<u64>,
    pub knowledge_scope: Option<KnowledgeScope>,
    pub stage: Stage,
}

impl UsageContext {
    pub fn new(purpose: Purpose, scene: Scene, scope_ref: Option<&str>) -> Self {
        let sequence = OPERATION_SEQUENCE.fetch_add(1, Ordering::Relaxed) + 1;
        Self {
            purpose,
            scene,
            scope_ref: scope_ref.map(|value| bounded(value, HANDLE_COLUMNS)),
            operation_id: format!("op:{:x}:{sequence}", meter_boot()),
            origin_purpose: purpose,
            batch_id: None,
            memory_domain_ref: None,
            binding_generation: None,
            knowledge_scope: None,
            stage: Stage::Initial,
        }
    }

    pub fn clone_for_stage(&self, purpose: Purpose, stage: Stage) -> Self {
        Self {
            purpose,
            stage,
            ..self.clone()
        }
    }

    fn sanitize(&mut self) {
        self.scope_ref = bounded_option(self.scope_ref.take(), HANDLE_COLUMNS);
        self.operation_id = bounded(&self.operation_id, HANDLE_COLUMNS);
        self.batch_id = bounded_option(self.batch_id.take(), HANDLE_COLUMNS);
        self.memory_domain_ref = bounded_option(self.memory_domain_ref.take(), HANDLE_COLUMNS);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    ChatCompletions,
    Responses,
    AnthropicMessages,
    Images,
    Typesafe,
    #[default]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSnapshot {
    pub provider_id: String,
    pub model_id: String,
    pub protocol: Protocol,
    pub context_window_tokens: Option<u64>,
}

impl ModelSnapshot {
    pub fn new(
        provider_id: &str,
        model_id: &str,
        protocol: Protocol,
        context_window_tokens: u64,
    ) -> Self {
        Self {
            provider_id: bounded(provider_id, HANDLE_COLUMNS),
            model_id: bounded(model_id, MODEL_COLUMNS),
            protocol,
            context_window_tokens: (context_window_tokens > 0).then_some(context_window_tokens),
        }
    }

    fn sanitize(&mut self) {
        self.provider_id = bounded(&self.provider_id, HANDLE_COLUMNS);
        self.model_id = bounded(&self.model_id, MODEL_COLUMNS);
        if self.context_window_tokens == Some(0) {
            self.context_window_tokens = None;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Success,
    HttpError,
    Timeout,
    TransportError,
    InvalidResponse,
    Cancelled,
    Retired,
    Interrupted,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptStarted {
    pub meter_boot: u64,
    pub sequence: u64,
    pub started_at: u64,
    pub attribution: UsageContext,
    pub model: ModelSnapshot,
    pub context: ContextSnapshot,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptFinished {
    pub started: AttemptStarted,
    pub finished_at: u64,
    pub elapsed_ms: u64,
    pub outcome: Outcome,
    pub http_status: Option<u16>,
    pub reported_model: Option<String>,
    pub usage: NormalizedUsage,
}

pub struct Attempt {
    started: Option<AttemptStarted>,
    clock: Instant,
    usage: NormalizedUsage,
    reported_model: Option<String>,
}

impl Attempt {
    pub fn begin(
        mut attribution: UsageContext,
        mut model: ModelSnapshot,
        mut context: ContextSnapshot,
    ) -> Self {
        attribution.sanitize();
        model.sanitize();
        context.sanitize();
        let started = AttemptStarted {
            meter_boot: meter_boot(),
            sequence: ATTEMPT_SEQUENCE.fetch_add(1, Ordering::SeqCst) + 1,
            started_at: now(),
            attribution,
            model,
            context,
        };
        crate::events::emit_at(
            started.started_at,
            crate::events::EventKind::AiUsageStarted(Box::new(started.clone())),
        );
        Self {
            usage: NormalizedUsage::empty(started.model.protocol),
            started: Some(started),
            clock: Instant::now(),
            reported_model: None,
        }
    }

    pub fn started(&self) -> &AttemptStarted {
        self.started.as_ref().expect("attempt is active")
    }

    pub fn key(&self) -> (u64, u64) {
        let started = self.started();
        (started.meter_boot, started.sequence)
    }

    pub fn observe_response(&mut self, response: &Value) {
        self.usage = NormalizedUsage::from_response(self.started().model.protocol, response);
        self.reported_model = response
            .get("model")
            .and_then(Value::as_str)
            .map(|value| bounded(value, MODEL_COLUMNS))
            .filter(|value| !value.is_empty());
    }

    pub fn finish(mut self, outcome: Outcome, http_status: Option<u16>) {
        self.emit_finished(outcome, http_status);
    }

    fn emit_finished(&mut self, outcome: Outcome, http_status: Option<u16>) {
        let Some(started) = self.started.take() else {
            return;
        };
        let finished_at = now();
        let finished = AttemptFinished {
            started,
            finished_at,
            elapsed_ms: self.clock.elapsed().as_millis().min(u64::MAX as u128) as u64,
            outcome,
            http_status: http_status.filter(|status| (100..=599).contains(status)),
            reported_model: self.reported_model.take(),
            usage: std::mem::take(&mut self.usage),
        };
        crate::events::emit_at(
            finished_at,
            crate::events::EventKind::AiUsageFinished(Box::new(finished)),
        );
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        self.emit_finished(Outcome::Cancelled, None);
    }
}

pub fn meter_boot() -> u64 {
    *METER_BOOT.get_or_init(|| {
        let mut bytes = [0u8; 8];
        if getrandom::fill(&mut bytes).is_err() {
            let elapsed = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default();
            bytes = (elapsed.as_nanos() as u64 ^ u64::from(std::process::id())).to_le_bytes();
        }
        (u64::from_le_bytes(bytes) >> 1).max(1)
    })
}

pub fn allocated_sequence() -> u64 {
    ATTEMPT_SEQUENCE.load(Ordering::SeqCst)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn bounded(value: &str, columns: usize) -> String {
    crate::logging::safe_text(value.trim(), columns)
}

fn bounded_option(value: Option<String>, columns: usize) -> Option<String> {
    value
        .map(|value| bounded(&value, columns))
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests;
