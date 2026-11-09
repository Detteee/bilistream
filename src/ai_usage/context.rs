use super::Protocol;
use serde::{Deserialize, Serialize};
use serde_json::Value;

const SOURCE_LIMIT: usize = 16;
const OMISSION_LIMIT: usize = 16;
const SNAPSHOT_BYTES: usize = 8 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureState {
    Complete,
    #[default]
    Partial,
    Unsupported,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    PersonaRules,
    CurrentInput,
    History,
    Memory,
    MemberFacts,
    Knowledge,
    Meme,
    Aliases,
    ToolDefinitions,
    ToolResults,
    VisualDescription,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceCount {
    pub kind: SourceKind,
    pub chars: u64,
    pub items: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OmissionKind {
    TranscriptLines,
    TranscriptCharacters,
    PrivateHistory,
    AliasLimit,
    KnowledgeSkipped,
    KnowledgeExcerpt,
    MemoryLimit,
    MemberFactsLimit,
    MemeLimit,
    RichText,
    RichStructure,
    ImagesRemoved,
    SourceUnavailable,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Omission {
    pub kind: OmissionKind,
    pub items: Option<u32>,
    pub chars: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestShape {
    pub messages: u32,
    pub tool_definitions: u32,
    pub tool_results: u32,
    pub images: u32,
    pub text_chars: u64,
    pub complete: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextSnapshot {
    pub requested_output_tokens: Option<u64>,
    pub request: RequestShape,
    pub sources: Vec<SourceCount>,
    pub omissions: Vec<Omission>,
    pub capture_state: CaptureState,
}

impl ContextSnapshot {
    pub fn from_request(protocol: Protocol, request: &Value) -> Self {
        let mut capture = Capture {
            snapshot: Self {
                capture_state: CaptureState::Complete,
                request: RequestShape {
                    complete: true,
                    ..RequestShape::default()
                },
                ..Self::default()
            },
        };
        match protocol {
            Protocol::ChatCompletions | Protocol::AnthropicMessages => {
                capture.output_limit(request, "max_tokens");
                if protocol == Protocol::ChatCompletions
                    && request.get("max_completion_tokens").is_some()
                {
                    capture.output_limit(request, "max_completion_tokens");
                }
                if protocol == Protocol::AnthropicMessages {
                    capture.content(&request["system"], SourceKind::Other);
                }
                capture.messages(&request["messages"]);
            }
            Protocol::Responses => {
                capture.output_limit(request, "max_output_tokens");
                capture.content(&request["instructions"], SourceKind::Other);
                capture.responses_input(&request["input"]);
            }
            Protocol::Images => {
                capture.content(&request["prompt"], SourceKind::CurrentInput);
                capture.snapshot.request.images = request["reference_count"]
                    .as_u64()
                    .unwrap_or(0)
                    .min(u32::MAX as u64) as u32;
            }
            Protocol::Typesafe | Protocol::Unknown => {
                capture.snapshot.capture_state = CaptureState::Unsupported;
                capture.snapshot.request.complete = false;
                return capture.snapshot;
            }
        }
        match request.get("tools") {
            None | Some(Value::Null) => {}
            Some(Value::Array(tools)) => {
                capture.snapshot.request.tool_definitions =
                    tools.len().min(u32::MAX as usize) as u32;
                for tool in tools {
                    let definition = tool.get("function").unwrap_or(tool);
                    let chars = json_text_chars(definition);
                    capture.add(SourceKind::ToolDefinitions, chars, 1);
                }
            }
            Some(_) => capture.partial(),
        }
        if capture
            .snapshot
            .sources
            .iter()
            .any(|source| source.kind == SourceKind::Other && source.chars > 0)
        {
            capture.snapshot.capture_state = CaptureState::Partial;
        }
        capture.snapshot.sanitize();
        capture.snapshot
    }

    pub fn attribute_sources(&mut self, sources: &[SourceCount]) {
        let mut merged = Vec::<SourceCount>::new();
        let mut sum = Some(0u64);
        for source in sources {
            sum = sum.and_then(|value| value.checked_add(source.chars));
            if let Some(existing) = merged.iter_mut().find(|entry| entry.kind == source.kind) {
                existing.chars = existing.chars.saturating_add(source.chars);
                existing.items = existing.items.saturating_add(source.items);
            } else if merged.len() < SOURCE_LIMIT {
                merged.push(source.clone());
            } else {
                self.capture_state = CaptureState::Partial;
                return;
            }
        }
        let Some(sum) = sum.filter(|sum| *sum <= self.request.text_chars) else {
            self.capture_state = CaptureState::Partial;
            return;
        };
        let remaining = self.request.text_chars - sum;
        if remaining > 0 {
            if let Some(other) = merged
                .iter_mut()
                .find(|entry| entry.kind == SourceKind::Other)
            {
                other.chars = other.chars.saturating_add(remaining);
            } else {
                merged.push(SourceCount {
                    kind: SourceKind::Other,
                    chars: remaining,
                    items: 0,
                });
            }
        }
        self.sources = merged;
        self.capture_state = if self.request.complete
            && !self
                .sources
                .iter()
                .any(|source| source.kind == SourceKind::Other && source.chars > 0)
        {
            CaptureState::Complete
        } else if self.capture_state == CaptureState::Unsupported {
            CaptureState::Unsupported
        } else {
            CaptureState::Partial
        };
        self.sanitize();
    }

    pub fn record_omission(&mut self, omission: Omission) {
        if let Some(existing) = self
            .omissions
            .iter_mut()
            .find(|entry| entry.kind == omission.kind)
        {
            existing.items = existing
                .items
                .zip(omission.items)
                .and_then(|(previous, added)| previous.checked_add(added));
            existing.chars = existing
                .chars
                .zip(omission.chars)
                .and_then(|(previous, added)| previous.checked_add(added));
        } else if self.omissions.len() < OMISSION_LIMIT {
            self.omissions.push(omission);
        } else {
            self.capture_state = CaptureState::Partial;
        }
    }

    pub(super) fn sanitize(&mut self) {
        if self.sources.len() > SOURCE_LIMIT || self.omissions.len() > OMISSION_LIMIT {
            self.sources.truncate(SOURCE_LIMIT);
            self.omissions.truncate(OMISSION_LIMIT);
            self.capture_state = CaptureState::Partial;
        }
        self.requested_output_tokens = self
            .requested_output_tokens
            .filter(|count| *count > 0 && *count <= i64::MAX as u64);
        let sum = self
            .sources
            .iter()
            .try_fold(0u64, |total, source| total.checked_add(source.chars));
        if sum.is_none_or(|sum| sum > self.request.text_chars) {
            self.sources.clear();
            if self.request.text_chars > 0 {
                self.sources.push(SourceCount {
                    kind: SourceKind::Other,
                    chars: self.request.text_chars,
                    items: 0,
                });
            }
            self.capture_state = CaptureState::Partial;
        } else if sum.is_some_and(|sum| sum < self.request.text_chars) {
            self.capture_state = CaptureState::Partial;
        }
        if !self.request.complete && self.capture_state != CaptureState::Unsupported {
            self.capture_state = CaptureState::Partial;
        }
        if serde_json::to_vec(self).map_or(true, |encoded| encoded.len() > SNAPSHOT_BYTES) {
            self.sources.clear();
            self.omissions.clear();
            self.capture_state = CaptureState::Partial;
        }
    }
}

struct Capture {
    snapshot: ContextSnapshot,
}

impl Capture {
    fn partial(&mut self) {
        self.snapshot.capture_state = CaptureState::Partial;
        self.snapshot.request.complete = false;
    }

    fn output_limit(&mut self, request: &Value, key: &str) {
        self.snapshot.requested_output_tokens = request
            .get(key)
            .and_then(Value::as_u64)
            .filter(|count| *count > 0 && *count <= i64::MAX as u64);
        if request.get(key).is_some() && self.snapshot.requested_output_tokens.is_none() {
            self.partial();
        }
    }

    fn add(&mut self, kind: SourceKind, chars: u64, items: u32) {
        self.snapshot.request.text_chars = self.snapshot.request.text_chars.saturating_add(chars);
        if let Some(source) = self
            .snapshot
            .sources
            .iter_mut()
            .find(|source| source.kind == kind)
        {
            source.chars = source.chars.saturating_add(chars);
            source.items = source.items.saturating_add(items);
        } else {
            self.snapshot
                .sources
                .push(SourceCount { kind, chars, items });
        }
    }

    fn text(&mut self, value: &Value, kind: SourceKind) {
        match value {
            Value::String(text) => self.add(kind, text.chars().count() as u64, 1),
            Value::Null => {}
            _ => self.partial(),
        }
    }

    fn messages(&mut self, messages: &Value) {
        let Some(messages) = messages.as_array() else {
            self.partial();
            return;
        };
        for message in messages {
            self.message(message);
        }
    }

    fn message(&mut self, message: &Value) {
        self.snapshot.request.messages = self.snapshot.request.messages.saturating_add(1);
        let kind = match message.get("role").and_then(Value::as_str) {
            Some("system" | "developer") => SourceKind::Other,
            Some("tool") => {
                self.snapshot.request.tool_results =
                    self.snapshot.request.tool_results.saturating_add(1);
                SourceKind::ToolResults
            }
            Some("user" | "assistant") => SourceKind::Other,
            _ => {
                self.partial();
                SourceKind::Other
            }
        };
        self.content(&message["content"], kind);
        if let Some(calls) = message.get("tool_calls") {
            if let Some(calls) = calls.as_array() {
                for call in calls {
                    self.text(&call["function"]["arguments"], SourceKind::ToolResults);
                    self.text(&call["function"]["name"], SourceKind::ToolResults);
                }
            } else if !calls.is_null() {
                self.partial();
            }
        }
    }

    fn responses_input(&mut self, input: &Value) {
        match input {
            Value::String(_) => {
                self.snapshot.request.messages = 1;
                self.text(input, SourceKind::Other);
            }
            Value::Array(items) => {
                for item in items {
                    match item.get("type").and_then(Value::as_str) {
                        Some("function_call_output") => {
                            self.snapshot.request.tool_results =
                                self.snapshot.request.tool_results.saturating_add(1);
                            self.content(&item["output"], SourceKind::ToolResults);
                        }
                        Some("function_call") => {
                            self.text(&item["arguments"], SourceKind::ToolResults);
                            self.text(&item["name"], SourceKind::ToolResults);
                        }
                        None | Some("message") => {
                            self.message(item);
                        }
                        _ => self.partial(),
                    }
                }
            }
            _ => self.partial(),
        }
    }

    fn content(&mut self, content: &Value, kind: SourceKind) {
        match content {
            Value::Null => {}
            Value::String(_) => self.text(content, kind),
            Value::Array(blocks) => {
                for block in blocks {
                    match block.get("type").and_then(Value::as_str) {
                        Some("text" | "input_text" | "output_text") => {
                            self.text(&block["text"], kind)
                        }
                        Some("image" | "image_url" | "input_image") => {
                            self.snapshot.request.images =
                                self.snapshot.request.images.saturating_add(1);
                        }
                        Some("tool_result") => {
                            self.snapshot.request.tool_results =
                                self.snapshot.request.tool_results.saturating_add(1);
                            self.content(&block["content"], SourceKind::ToolResults);
                        }
                        Some("tool_use") => {
                            self.text(&block["name"], SourceKind::ToolResults);
                            self.add(SourceKind::ToolResults, json_text_chars(&block["input"]), 1);
                        }
                        Some("thinking") => self.text(&block["thinking"], kind),
                        Some("redacted_thinking") => self.partial(),
                        _ => self.partial(),
                    }
                }
            }
            _ => self.partial(),
        }
    }
}

fn json_text_chars(value: &Value) -> u64 {
    match value {
        Value::String(text) => text.chars().count() as u64,
        Value::Array(values) => values.iter().fold(0u64, |sum, value| {
            sum.saturating_add(json_text_chars(value))
        }),
        Value::Object(values) => values.iter().fold(0u64, |sum, (key, value)| {
            sum.saturating_add(key.chars().count() as u64)
                .saturating_add(json_text_chars(value))
        }),
        _ => 0,
    }
}
