use super::*;
use crate::events::{Bus, EventKind};
use serde_json::json;
use std::sync::Arc;

fn model(protocol: Protocol) -> ModelSnapshot {
    ModelSnapshot::new("provider-one", "model-one", protocol, 32_000)
}

fn context() -> UsageContext {
    UsageContext::new(Purpose::Reply, Scene::BiliRoom, Some("room:1"))
}

fn request() -> Value {
    json!({
        "messages": [{"role": "user", "content": "你好"}],
        "max_tokens": 8_000,
    })
}

fn attempt() -> Attempt {
    Attempt::begin(
        context(),
        model(Protocol::ChatCompletions),
        ContextSnapshot::from_request(Protocol::ChatCompletions, &request()),
    )
}

fn chat_usage() -> Value {
    json!({
        "model": "model-one",
        "usage": {
            "prompt_tokens": 100,
            "completion_tokens": 20,
            "total_tokens": 120,
            "prompt_tokens_details": {"cached_tokens": 30, "cache_write_tokens": 10},
            "completion_tokens_details": {"reasoning_tokens": 5},
        },
    })
}

#[test]
fn chat_usage_preserves_subsets_without_adding_them_again() {
    let usage = NormalizedUsage::from_response(Protocol::ChatCompletions, &chat_usage());
    assert_eq!(usage.state, UsageState::Complete);
    assert_eq!(usage.input_tokens, Some(100));
    assert_eq!(usage.output_tokens, Some(20));
    assert_eq!(usage.total_tokens, Some(120));
    assert_eq!(usage.cache_read_tokens, Some(30));
    assert_eq!(usage.cache_write_tokens, Some(10));
    assert_eq!(usage.reasoning_tokens, Some(5));
    assert_eq!(usage.total_source, Some(TotalSource::Reported));
    assert_eq!(usage.unallocated_tokens(), Some(0));
}

#[test]
fn responses_supports_cache_writes_and_derives_total_from_reported_counts() {
    let usage = NormalizedUsage::from_response(
        Protocol::Responses,
        &json!({"usage": {
            "input_tokens": 75,
            "output_tokens": 1186,
            "input_tokens_details": {"cached_tokens": 20, "cache_write_tokens": 15},
            "output_tokens_details": {"reasoning_tokens": 1024},
        }}),
    );
    assert_eq!(usage.state, UsageState::Complete);
    assert_eq!(usage.total_tokens, Some(1261));
    assert_eq!(usage.reasoning_tokens, Some(1024));
    assert_eq!(usage.cache_write_tokens, Some(15));
    assert_eq!(usage.total_source, Some(TotalSource::DerivedFromReported));
}

#[test]
fn anthropic_input_includes_cache_components_once() {
    let usage = NormalizedUsage::from_response(
        Protocol::AnthropicMessages,
        &json!({"usage": {
            "input_tokens": 100,
            "cache_read_input_tokens": 200,
            "cache_creation_input_tokens": 300,
            "cache_creation": {"ephemeral_5m_input_tokens": 200, "ephemeral_1h_input_tokens": 100},
            "output_tokens": 50,
            "output_tokens_details": {"thinking_tokens": 25},
            "iterations": [{"input_tokens": 99999, "output_tokens": 99999}],
        }}),
    );
    assert_eq!(usage.state, UsageState::Complete);
    assert_eq!(usage.input_tokens, Some(600));
    assert_eq!(usage.total_tokens, Some(650));
    assert_eq!(usage.cache_write_tokens, Some(300));
    assert_eq!(usage.reasoning_tokens, Some(25));
}

#[test]
fn missing_anthropic_cache_components_do_not_become_zero() {
    let usage = NormalizedUsage::from_response(
        Protocol::AnthropicMessages,
        &json!({"usage": {"input_tokens": 100, "output_tokens": 20}}),
    );
    assert_eq!(usage.state, UsageState::Partial);
    assert_eq!(usage.input_tokens, None);
    assert_eq!(usage.total_tokens, None);
    assert_eq!(usage.output_tokens, Some(20));
    assert_eq!(usage.cache_read_tokens, None);
}

#[test]
fn missing_optional_usage_differs_from_explicit_zero() {
    let missing = NormalizedUsage::from_response(Protocol::Responses, &json!({}));
    assert_eq!(missing.state, UsageState::Missing);
    assert_eq!(missing.total_tokens, None);
    let zero = NormalizedUsage::from_response(
        Protocol::Responses,
        &json!({"usage": {"input_tokens": 0, "output_tokens": 0, "total_tokens": 0}}),
    );
    assert_eq!(zero.state, UsageState::Complete);
    assert_eq!(zero.total_tokens, Some(0));
    assert_eq!(zero.cache_read_tokens, None);
    let detailed_zero = NormalizedUsage::from_response(
        Protocol::Responses,
        &json!({"usage": {
            "input_tokens": 0, "output_tokens": 0,
            "input_tokens_details": {"cached_tokens": 0, "cache_write_tokens": 0},
            "output_tokens_details": {"reasoning_tokens": 0},
        }}),
    );
    assert_eq!(detailed_zero.cache_read_tokens, Some(0));
    assert_eq!(detailed_zero.reasoning_tokens, Some(0));
}

#[test]
fn total_only_receipt_keeps_unallocated_tokens() {
    let usage = NormalizedUsage::from_response(
        Protocol::ChatCompletions,
        &json!({"usage": {"total_tokens": 2345}}),
    );
    assert_eq!(usage.state, UsageState::Partial);
    assert_eq!(usage.total_tokens, Some(2345));
    assert_eq!(usage.input_tokens, None);
    assert_eq!(usage.output_tokens, None);
    assert_eq!(usage.unallocated_tokens(), Some(2345));
}

#[test]
fn nested_usage_and_undocumented_typesafe_are_not_counted() {
    let nested = json!({"result": {"usage": {"total_tokens": 120}}});
    assert_eq!(
        NormalizedUsage::from_response(Protocol::ChatCompletions, &nested).state,
        UsageState::Missing,
    );
    let unsupported = NormalizedUsage::from_response(Protocol::Typesafe, &chat_usage());
    assert_eq!(unsupported.state, UsageState::Unsupported);
    assert_eq!(unsupported.total_tokens, None);
}

#[test]
fn invalid_counts_and_overflow_do_not_enter_valid_totals() {
    for invalid in [json!(-1), json!(1.5), json!("10"), json!(u64::MAX)] {
        let usage = NormalizedUsage::from_response(
            Protocol::Responses,
            &json!({"usage": {"input_tokens": invalid, "output_tokens": 20}}),
        );
        assert_eq!(usage.state, UsageState::Invalid);
        assert_eq!(usage.input_tokens, None);
        assert_eq!(usage.total_tokens, None);
        assert!(usage.issues.contains(&UsageIssue::InvalidInput));
    }
    let overflow = NormalizedUsage::from_response(
        Protocol::Responses,
        &json!({"usage": {"input_tokens": i64::MAX, "output_tokens": 1}}),
    );
    assert_eq!(overflow.total_tokens, None);
    assert!(overflow.issues.contains(&UsageIssue::Overflow));
}

#[test]
fn conflicting_total_and_impossible_subsets_are_explicit() {
    let mut response = chat_usage();
    response["usage"]["total_tokens"] = json!(119);
    let mismatch = NormalizedUsage::from_response(Protocol::ChatCompletions, &response);
    assert_eq!(mismatch.state, UsageState::Invalid);
    assert_eq!(mismatch.total_tokens, None);
    assert_eq!(mismatch.input_tokens, None);
    assert!(mismatch.issues.contains(&UsageIssue::TotalMismatch));
    response = chat_usage();
    response["usage"]["prompt_tokens_details"]["cached_tokens"] = json!(95);
    response["usage"]["completion_tokens_details"]["reasoning_tokens"] = json!(21);
    let subset = NormalizedUsage::from_response(Protocol::ChatCompletions, &response);
    assert_eq!(subset.state, UsageState::Invalid);
    assert_eq!(subset.total_tokens, Some(120));
    assert_eq!(subset.cache_read_tokens, None);
    assert_eq!(subset.reasoning_tokens, None);
    assert!(subset.issues.contains(&UsageIssue::CacheExceedsInput));
    assert!(subset.issues.contains(&UsageIssue::ReasoningExceedsOutput));
}

#[test]
fn malformed_usage_and_details_are_distinct_from_no_receipt() {
    let malformed = NormalizedUsage::from_response(Protocol::Responses, &json!({"usage": []}));
    assert_eq!(malformed.state, UsageState::Invalid);
    assert!(malformed.issues.contains(&UsageIssue::MalformedUsage));
    let details = NormalizedUsage::from_response(
        Protocol::Responses,
        &json!({"usage": {"input_tokens": 10, "output_tokens": 2, "input_tokens_details": []}}),
    );
    assert_eq!(details.total_tokens, Some(12));
    assert!(details.issues.contains(&UsageIssue::MalformedDetails));
}

#[test]
fn final_request_capture_counts_unicode_text_and_never_image_payloads() {
    let body = json!({
        "messages": [
            {"role": "system", "content": "角色规则"},
            {"role": "user", "content": [
                {"type": "text", "text": "你好🙂"},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,synthetic-private-image"}},
            ]},
            {"role": "tool", "content": "工具结果"},
        ],
        "max_tokens": 1024,
    });
    let mut snapshot = ContextSnapshot::from_request(Protocol::ChatCompletions, &body);
    assert_eq!(snapshot.request.text_chars, 11);
    assert_eq!(snapshot.request.images, 1);
    assert_eq!(snapshot.request.messages, 3);
    assert_eq!(snapshot.request.tool_results, 1);
    assert_eq!(snapshot.requested_output_tokens, Some(1024));
    assert_eq!(snapshot.capture_state, CaptureState::Partial);
    assert!(snapshot.request.complete);
    snapshot.attribute_sources(&[
        SourceCount {
            kind: SourceKind::PersonaRules,
            chars: 4,
            items: 1,
        },
        SourceCount {
            kind: SourceKind::CurrentInput,
            chars: 3,
            items: 1,
        },
        SourceCount {
            kind: SourceKind::ToolResults,
            chars: 4,
            items: 1,
        },
    ]);
    assert_eq!(snapshot.capture_state, CaptureState::Complete);
    assert_eq!(
        snapshot
            .sources
            .iter()
            .map(|source| source.chars)
            .sum::<u64>(),
        11
    );
    let encoded = serde_json::to_string(&snapshot).unwrap();
    for private in ["角色规则", "你好", "工具结果", "synthetic-private-image"] {
        assert!(!encoded.contains(private));
    }
}

#[test]
fn response_and_anthropic_tool_rounds_have_their_own_shapes() {
    let responses = json!({
        "instructions": "规则",
        "input": [
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "问题"}]},
            {"type": "function_call", "name": "search", "arguments": "{}"},
            {"type": "function_call_output", "output": "结果"},
        ],
        "tools": [{"type": "function", "name": "search", "description": "查询", "parameters": {"type": "object"}}],
        "max_output_tokens": 768,
    });
    let snapshot = ContextSnapshot::from_request(Protocol::Responses, &responses);
    assert_eq!(snapshot.request.messages, 1);
    assert_eq!(snapshot.request.tool_results, 1);
    assert_eq!(snapshot.request.tool_definitions, 1);
    assert_eq!(snapshot.requested_output_tokens, Some(768));
    let mut continued = responses.clone();
    continued["input"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type": "function_call_output", "output": "更多结果"}));
    continued["tools"] = Value::Null;
    let next = ContextSnapshot::from_request(Protocol::Responses, &continued);
    assert_eq!(next.request.tool_results, 2);
    assert_eq!(next.request.tool_definitions, 0);
    assert_ne!(next.request.text_chars, snapshot.request.text_chars);
    let anthropic = json!({
        "system": [{"type": "text", "text": "规则"}],
        "messages": [{"role": "user", "content": [
            {"type": "tool_result", "content": "结果"},
            {"type": "image", "source": {"type": "base64", "data": "not-counted"}},
        ]}],
        "max_tokens": 256,
    });
    let snapshot = ContextSnapshot::from_request(Protocol::AnthropicMessages, &anthropic);
    assert_eq!(snapshot.request.text_chars, 4);
    assert_eq!(snapshot.request.images, 1);
    assert_eq!(snapshot.request.tool_results, 1);
    assert_eq!(snapshot.requested_output_tokens, Some(256));
}

#[test]
fn source_attribution_cannot_exceed_request_and_omissions_keep_unknown_counts() {
    let mut snapshot = ContextSnapshot::from_request(Protocol::ChatCompletions, &request());
    snapshot.attribute_sources(&[SourceCount {
        kind: SourceKind::Memory,
        chars: 999,
        items: 1,
    }]);
    assert_eq!(snapshot.capture_state, CaptureState::Partial);
    assert_eq!(
        snapshot
            .sources
            .iter()
            .map(|source| source.chars)
            .sum::<u64>(),
        2
    );
    snapshot.record_omission(Omission {
        kind: OmissionKind::TranscriptLines,
        items: Some(4),
        chars: Some(50),
    });
    snapshot.record_omission(Omission {
        kind: OmissionKind::TranscriptLines,
        items: None,
        chars: None,
    });
    assert_eq!(snapshot.omissions.len(), 1);
    assert_eq!(snapshot.omissions[0].items, None);
    assert_eq!(snapshot.omissions[0].chars, None);
    assert!(serde_json::to_vec(&snapshot).unwrap().len() <= 8192);
}

#[test]
fn unknown_shape_and_unknown_window_are_not_zero() {
    let snapshot = ContextSnapshot::from_request(Protocol::Typesafe, &request());
    assert_eq!(snapshot.capture_state, CaptureState::Unsupported);
    assert!(!snapshot.request.complete);
    assert_eq!(snapshot.requested_output_tokens, None);
    let unknown = ModelSnapshot::new("provider", "model", Protocol::Responses, 0);
    assert_eq!(unknown.context_window_tokens, None);
    let unknown_block = ContextSnapshot::from_request(
        Protocol::Responses,
        &json!({"input": [{"type": "compaction", "encrypted_content": "synthetic-private"}]}),
    );
    assert_eq!(unknown_block.capture_state, CaptureState::Partial);
    assert!(!unknown_block.request.complete);
}

#[test]
fn cancelling_emits_a_terminal_receipt_without_inventing_usage() {
    let bus = Arc::new(Bus::new());
    let mut receiver = bus.register("usage", 4, |_| true);
    bus.seal();
    crate::events::with_sync_test_bus(bus, || drop(attempt()));
    let first = receiver.try_recv().unwrap();
    let last = receiver.try_recv().unwrap();
    let EventKind::AiUsageStarted(started) = &first.kind else {
        panic!("start missing")
    };
    let EventKind::AiUsageFinished(finished) = &last.kind else {
        panic!("terminal missing")
    };
    assert_eq!(started.as_ref(), &finished.started);
    assert_eq!(finished.outcome, Outcome::Cancelled);
    assert_eq!(finished.usage.state, UsageState::Missing);
    assert_eq!(finished.usage.total_tokens, None);
    assert!(receiver.try_recv().is_err());
}

#[test]
fn returned_usage_survives_cancellation_or_malformed_semantics() {
    for outcome in [None, Some(Outcome::InvalidResponse), Some(Outcome::Retired)] {
        let bus = Arc::new(Bus::new());
        let mut receiver = bus.register("usage", 4, |_| true);
        bus.seal();
        crate::events::with_sync_test_bus(bus, || {
            let mut active = attempt();
            active.observe_response(&chat_usage());
            if let Some(outcome) = outcome {
                active.finish(outcome, Some(200));
            }
        });
        receiver.try_recv().unwrap();
        let event = receiver.try_recv().unwrap();
        let EventKind::AiUsageFinished(finished) = &event.kind else {
            panic!("terminal missing")
        };
        assert_eq!(finished.outcome, outcome.unwrap_or(Outcome::Cancelled));
        assert_eq!(finished.usage.total_tokens, Some(120));
        assert_eq!(finished.reported_model.as_deref(), Some("model-one"));
        assert!(receiver.try_recv().is_err());
    }
}

#[tokio::test]
async fn future_timeout_drops_the_same_guard_beneath_the_caller() {
    let bus = Arc::new(Bus::new());
    let mut receiver = bus.register("usage", 4, |_| true);
    bus.seal();
    crate::events::with_test_bus(bus, async {
        let timed = tokio::time::timeout(std::time::Duration::from_millis(1), async {
            let _attempt = attempt();
            std::future::pending::<()>().await;
        })
        .await;
        assert!(timed.is_err());
    })
    .await;
    receiver.try_recv().unwrap();
    let event = receiver.try_recv().unwrap();
    let EventKind::AiUsageFinished(finished) = &event.kind else {
        panic!("terminal missing")
    };
    assert_eq!(finished.outcome, Outcome::Cancelled);
    assert_eq!(finished.usage.total_tokens, None);
}

#[test]
fn different_attempts_share_operation_but_not_identity_or_capacity_snapshot() {
    let bus = Arc::new(Bus::new());
    let mut receiver = bus.register("usage", 8, |_| true);
    bus.seal();
    crate::events::with_sync_test_bus(bus, || {
        let mut origin = context();
        origin.memory_domain_ref = Some("qq:3:binding-1".into());
        origin.binding_generation = Some(4);
        let visual = origin.clone_for_stage(Purpose::Vision, Stage::ImageFacts);
        assert_eq!(visual.scene, Scene::BiliRoom);
        assert_eq!(visual.origin_purpose, Purpose::Reply);
        let first = Attempt::begin(
            origin,
            model(Protocol::Responses),
            ContextSnapshot::default(),
        );
        let mut changed_model = model(Protocol::Responses);
        changed_model.context_window_tokens = Some(64_000);
        let second = Attempt::begin(visual, changed_model, ContextSnapshot::default());
        assert_ne!(first.key(), second.key());
        assert_eq!(first.key().0, second.key().0);
        assert!(allocated_sequence() >= second.key().1);
        first.finish(Outcome::Success, Some(200));
        second.finish(Outcome::Success, Some(200));
    });
    let first = receiver.try_recv().unwrap();
    let second = receiver.try_recv().unwrap();
    let EventKind::AiUsageStarted(first) = &first.kind else {
        panic!("start missing")
    };
    let EventKind::AiUsageStarted(second) = &second.kind else {
        panic!("start missing")
    };
    assert_eq!(
        first.attribution.operation_id,
        second.attribution.operation_id
    );
    assert_eq!(first.model.context_window_tokens, Some(32_000));
    assert_eq!(second.model.context_window_tokens, Some(64_000));
    assert_eq!(
        second.attribution.memory_domain_ref.as_deref(),
        Some("qq:3:binding-1")
    );
    assert_eq!(second.attribution.binding_generation, Some(4));
}

#[test]
fn saturated_consumer_cannot_block_attempt_drop() {
    let bus = Arc::new(Bus::new());
    let mut receiver = bus.register("full", 1, |_| true);
    bus.seal();
    crate::events::with_sync_test_bus(Arc::clone(&bus), || {
        let mut active = attempt();
        active.observe_response(&chat_usage());
        active.finish(Outcome::Success, Some(200));
    });
    assert!(matches!(
        receiver.try_recv().unwrap().kind,
        EventKind::AiUsageStarted(_)
    ));
    assert!(receiver.try_recv().is_err());
    assert_eq!(bus.dropped(), vec![("unsealed", 0), ("full", 1)]);
}

#[test]
fn oversized_and_control_metadata_are_bounded_before_emission() {
    let bus = Arc::new(Bus::new());
    let mut receiver = bus.register("usage", 4, |_| true);
    bus.seal();
    crate::events::with_sync_test_bus(bus, || {
        let mut attribution = context();
        attribution.batch_id = Some("b".repeat(10000));
        let mut model = model(Protocol::Responses);
        model.model_id = "model\nline".into();
        let snapshot = ContextSnapshot {
            sources: (0..100)
                .map(|_| SourceCount {
                    kind: SourceKind::Other,
                    chars: 100,
                    items: 1,
                })
                .collect(),
            ..ContextSnapshot::default()
        };
        Attempt::begin(attribution, model, snapshot).finish(Outcome::Success, Some(999));
    });
    receiver.try_recv().unwrap();
    let event = receiver.try_recv().unwrap();
    let EventKind::AiUsageFinished(finished) = &event.kind else {
        panic!("terminal missing")
    };
    assert!(
        finished
            .started
            .attribution
            .batch_id
            .as_ref()
            .unwrap()
            .len()
            < 1024
    );
    assert!(!finished.started.model.model_id.contains('\n'));
    assert!(finished.started.context.sources.len() <= 16);
    assert_eq!(finished.http_status, None);
    assert_eq!(
        finished.started.context.capture_state,
        CaptureState::Partial
    );
}
