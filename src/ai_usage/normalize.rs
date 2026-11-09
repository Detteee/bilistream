use super::Protocol;
use serde::{Deserialize, Serialize};
use serde_json::Value;

const MAX_TOKENS: u64 = i64::MAX as u64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageState {
    #[default]
    Missing,
    Partial,
    Complete,
    Invalid,
    Unsupported,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TotalSource {
    Reported,
    DerivedFromReported,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageIssue {
    MalformedUsage,
    MalformedDetails,
    InvalidInput,
    InvalidOutput,
    InvalidTotal,
    InvalidCacheRead,
    InvalidCacheWrite,
    InvalidReasoning,
    TotalMismatch,
    CacheExceedsInput,
    ReasoningExceedsOutput,
    Overflow,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NormalizedUsage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    pub state: UsageState,
    pub total_source: Option<TotalSource>,
    pub issues: Vec<UsageIssue>,
}

impl NormalizedUsage {
    pub fn empty(protocol: Protocol) -> Self {
        Self {
            state: if matches!(protocol, Protocol::Typesafe | Protocol::Unknown) {
                UsageState::Unsupported
            } else {
                UsageState::Missing
            },
            ..Self::default()
        }
    }

    pub fn from_response(protocol: Protocol, response: &Value) -> Self {
        let mut result = Self::empty(protocol);
        if result.state == UsageState::Unsupported {
            return result;
        }
        let Some(usage) = response.get("usage").filter(|value| !value.is_null()) else {
            return result;
        };
        if !usage.is_object() {
            result.issues.push(UsageIssue::MalformedUsage);
            result.state = UsageState::Invalid;
            return result;
        }
        match protocol {
            Protocol::ChatCompletions => result.openai(
                usage,
                "prompt_tokens",
                "completion_tokens",
                "prompt_tokens_details",
                "completion_tokens_details",
            ),
            Protocol::Responses | Protocol::Images => result.openai(
                usage,
                "input_tokens",
                "output_tokens",
                "input_tokens_details",
                "output_tokens_details",
            ),
            Protocol::AnthropicMessages => result.anthropic(usage),
            Protocol::Typesafe | Protocol::Unknown => unreachable!(),
        }
        result.validate();
        result.state = if !result.issues.is_empty() {
            UsageState::Invalid
        } else if result.input_tokens.is_some()
            && result.output_tokens.is_some()
            && result.total_tokens.is_some()
        {
            UsageState::Complete
        } else if result.input_tokens.is_some()
            || result.output_tokens.is_some()
            || result.total_tokens.is_some()
            || result.cache_read_tokens.is_some()
            || result.cache_write_tokens.is_some()
            || result.reasoning_tokens.is_some()
        {
            UsageState::Partial
        } else {
            UsageState::Missing
        };
        result
    }

    pub fn unallocated_tokens(&self) -> Option<u64> {
        let total = self.total_tokens?;
        let split = self
            .input_tokens
            .unwrap_or(0)
            .checked_add(self.output_tokens.unwrap_or(0))?;
        total.checked_sub(split)
    }

    fn count(&mut self, value: &Value, key: &str, issue: UsageIssue) -> Option<u64> {
        match value.get(key) {
            None | Some(Value::Null) => None,
            Some(number) => match number.as_u64().filter(|count| *count <= MAX_TOKENS) {
                Some(count) => Some(count),
                None => {
                    self.issue(issue);
                    None
                }
            },
        }
    }

    fn details<'a>(&mut self, value: &'a Value, key: &str) -> &'a Value {
        let details = &value[key];
        if !details.is_null() && !details.is_object() {
            self.issue(UsageIssue::MalformedDetails);
            &Value::Null
        } else {
            details
        }
    }

    fn openai(
        &mut self,
        usage: &Value,
        input_key: &str,
        output_key: &str,
        input_details_key: &str,
        output_details_key: &str,
    ) {
        self.input_tokens = self.count(usage, input_key, UsageIssue::InvalidInput);
        self.output_tokens = self.count(usage, output_key, UsageIssue::InvalidOutput);
        self.total_tokens = self.count(usage, "total_tokens", UsageIssue::InvalidTotal);
        if self.total_tokens.is_some() {
            self.total_source = Some(TotalSource::Reported);
        }
        let input_details = self.details(usage, input_details_key);
        self.cache_read_tokens =
            self.count(input_details, "cached_tokens", UsageIssue::InvalidCacheRead);
        self.cache_write_tokens = self.count(
            input_details,
            "cache_write_tokens",
            UsageIssue::InvalidCacheWrite,
        );
        let output_details = self.details(usage, output_details_key);
        self.reasoning_tokens = self.count(
            output_details,
            "reasoning_tokens",
            UsageIssue::InvalidReasoning,
        );
    }

    fn anthropic(&mut self, usage: &Value) {
        let uncached = self.count(usage, "input_tokens", UsageIssue::InvalidInput);
        self.cache_read_tokens = self.count(
            usage,
            "cache_read_input_tokens",
            UsageIssue::InvalidCacheRead,
        );
        self.cache_write_tokens = self.count(
            usage,
            "cache_creation_input_tokens",
            UsageIssue::InvalidCacheWrite,
        );
        if let (Some(input), Some(read), Some(write)) =
            (uncached, self.cache_read_tokens, self.cache_write_tokens)
        {
            self.input_tokens = input
                .checked_add(read)
                .and_then(|sum| sum.checked_add(write))
                .filter(|sum| *sum <= MAX_TOKENS);
            if self.input_tokens.is_none() {
                self.issue(UsageIssue::Overflow);
            }
        }
        self.output_tokens = self.count(usage, "output_tokens", UsageIssue::InvalidOutput);
        self.total_tokens = self.count(usage, "total_tokens", UsageIssue::InvalidTotal);
        if self.total_tokens.is_some() {
            self.total_source = Some(TotalSource::Reported);
        }
        let output_details = self.details(usage, "output_tokens_details");
        self.reasoning_tokens = self.count(
            output_details,
            "thinking_tokens",
            UsageIssue::InvalidReasoning,
        );
    }

    fn validate(&mut self) {
        if let (Some(input), Some(output)) = (self.input_tokens, self.output_tokens) {
            match input.checked_add(output).filter(|sum| *sum <= MAX_TOKENS) {
                Some(sum) => match self.total_tokens {
                    Some(total) if total != sum => {
                        self.issue(UsageIssue::TotalMismatch);
                        self.input_tokens = None;
                        self.output_tokens = None;
                        self.total_tokens = None;
                        self.total_source = None;
                    }
                    None if !self.issues.contains(&UsageIssue::InvalidTotal) => {
                        self.total_tokens = Some(sum);
                        self.total_source = Some(TotalSource::DerivedFromReported);
                    }
                    _ => {}
                },
                None => {
                    self.issue(UsageIssue::Overflow);
                    self.total_tokens = None;
                    self.total_source = None;
                }
            }
        }
        if let Some(total) = self.total_tokens {
            if self.input_tokens.is_some_and(|input| input > total)
                || self.output_tokens.is_some_and(|output| output > total)
            {
                self.issue(UsageIssue::TotalMismatch);
                self.input_tokens = None;
                self.output_tokens = None;
                self.total_tokens = None;
                self.total_source = None;
            }
        }
        if let Some(input) = self.input_tokens {
            let cache_sum = match (self.cache_read_tokens, self.cache_write_tokens) {
                (Some(read), Some(write)) => read.checked_add(write),
                (Some(read), None) => Some(read),
                (None, Some(write)) => Some(write),
                (None, None) => Some(0),
            };
            if cache_sum.is_none_or(|cache| cache > input) {
                self.issue(UsageIssue::CacheExceedsInput);
                self.cache_read_tokens = None;
                self.cache_write_tokens = None;
            }
        }
        if self
            .output_tokens
            .zip(self.reasoning_tokens)
            .is_some_and(|(output, reasoning)| reasoning > output)
        {
            self.issue(UsageIssue::ReasoningExceedsOutput);
            self.reasoning_tokens = None;
        }
    }

    fn issue(&mut self, issue: UsageIssue) {
        if !self.issues.contains(&issue) {
            self.issues.push(issue);
        }
    }
}
