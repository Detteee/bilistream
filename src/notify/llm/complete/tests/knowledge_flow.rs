use super::*;
use crate::ai_usage::{AttemptFinished, Purpose, Scene, Stage, UsageContext};
use crate::events::{Bus, Event, EventKind};
use crate::notify::llm::complete::flow_probe::{Batch, Response as ObservedResponse};
use tokio::sync::mpsc;

mod fixtures;
mod image_fallback;
mod live;

fn bounded_client() -> reqwest::Client {
    crate::install_crypto_provider();
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(REQUEST_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .build()
        .unwrap()
}

fn usage_bus() -> (Arc<Bus>, mpsc::Receiver<Arc<Event>>) {
    let bus = Arc::new(Bus::new());
    let receiver = bus.register("knowledge-flow-usage", 64, |kind| {
        matches!(
            kind,
            EventKind::AiUsageStarted(_) | EventKind::AiUsageFinished(_)
        )
    });
    bus.seal();
    (bus, receiver)
}

fn usage_report(receiver: &mut mpsc::Receiver<Arc<Event>>, expected: usize) -> Value {
    let mut starts = Vec::new();
    let mut attempts = Vec::<AttemptFinished>::new();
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

#[tokio::test]
async fn probe_refuses_plain_http_without_creating_usage() {
    let relay = Relay::start([Reply::text("must not send")]).await;
    let batch = Batch::new(10);
    let probe = batch.case("zero", 0).unwrap();
    let (bus, mut usage) = usage_bus();
    let result = crate::events::with_test_bus(
        bus,
        probe.scope(chat(
            &bounded_client(),
            &[relay.route(Protocol::ChatCompletions)],
            &turn(),
            None,
        )),
    )
    .await;
    assert_eq!(result, Err(Fail::NoRoute));
    assert!(relay.seen().is_empty());
    assert!(probe.snapshot().requests.is_empty());
    assert_eq!(probe.snapshot().denied, 1);
    assert_eq!(batch.snapshot().admitted, 0);
    assert_eq!(usage_report(&mut usage, 0)["state"], "no_attempts");
}

#[tokio::test]
async fn probe_preserves_last_allowed_answer_and_nested_usage_scope() {
    let relay = Relay::start([Reply::text("last allowed answer")]).await;
    let batch = Batch::new(1);
    let probe = batch.case("last", 1).unwrap();
    let (bus, mut usage) = usage_bus();
    let http = bounded_client();
    let routes = [relay.route(Protocol::ChatCompletions)];
    let messages = turn();
    let future = crate::notify::llm::usage::scope(
        UsageContext::new(Purpose::Reply, Scene::QqGroup, Some("synthetic-group")),
        Vec::new(),
        Vec::new(),
        crate::notify::llm::usage::stage(
            Purpose::Reply,
            Stage::Initial,
            Box::pin(chat(&http, &routes, &messages, None)),
        ),
    );
    let result = crate::events::with_test_bus(bus, probe.scope(future)).await;
    assert_eq!(result, Ok("last allowed answer".into()));
    assert_eq!(relay.seen().len(), 1);
    let snapshot = probe.snapshot();
    assert_eq!(snapshot.requests[0].body, relay.seen()[0].body);
    assert!(
        matches!(&snapshot.replies[0].response, ObservedResponse::Text { text } if text == "last allowed answer")
    );
    assert_eq!(usage_report(&mut usage, 1)["state"], "complete");
    assert_eq!(batch.snapshot().admitted, 1);
    assert_eq!(batch.snapshot().denied, 0);
}

#[tokio::test]
async fn probe_caps_tool_continuation_after_recording_requested_call() {
    let relay = Relay::start([
        Reply::tool("unknown", "not_mounted", json!({})),
        Reply::text("must not send"),
    ])
    .await;
    let tools = tools_at(relay.base());
    let batch = Batch::new(1);
    let probe = batch.case("tool", 1).unwrap();
    let result = probe
        .scope(chat(
            &bounded_client(),
            &[relay.route(Protocol::ChatCompletions)],
            &turn(),
            Some(&tools),
        ))
        .await;
    assert_eq!(result, Err(Fail::NoRoute));
    assert_eq!(relay.seen().len(), 1);
    assert!(relay.lookups().is_empty());
    let snapshot = probe.snapshot();
    assert_eq!(snapshot.denied, 1);
    assert!(
        matches!(&snapshot.replies[0].response, ObservedResponse::Tools { calls }
        if calls.len() == 1 && calls[0].name == "not_mounted")
    );
}

#[tokio::test]
async fn probe_caps_fallback_and_keeps_failed_http_usage() {
    let first = Relay::start([Reply::status(503)]).await;
    let second = Relay::start([Reply::text("must not send")]).await;
    let batch = Batch::new(1);
    let probe = batch.case("fallback", 2).unwrap();
    let (bus, mut usage) = usage_bus();
    let result = crate::events::with_test_bus(
        bus,
        probe.scope(chat(
            &bounded_client(),
            &[
                first.route(Protocol::ChatCompletions),
                second.route(Protocol::ChatCompletions),
            ],
            &turn(),
            None,
        )),
    )
    .await;
    assert_eq!(result, Err(Fail::NoRoute));
    assert_eq!(first.seen().len(), 1);
    assert!(second.seen().is_empty());
    assert_eq!(batch.snapshot().admitted, 1);
    assert_eq!(probe.snapshot().denied, 1);
    let report = usage_report(&mut usage, 1);
    assert_eq!(report["attempts"][0]["outcome"], "http_error");
    assert_eq!(report["attempts"][0]["http_status"], 503);
}

#[tokio::test]
async fn probe_cases_share_one_batch_cap_and_cannot_reset_names() {
    let relay = Relay::start([Reply::text("first"), Reply::text("must not send")]).await;
    let batch = Batch::new(1);
    let first = batch.case("first", 1).unwrap();
    let second = batch.case("second", 1).unwrap();
    assert!(batch.case("first", 2).is_err());
    let http = bounded_client();
    let routes = [relay.route(Protocol::ChatCompletions)];
    let messages = turn();
    assert_eq!(
        first.scope(chat(&http, &routes, &messages, None)).await,
        Ok("first".into())
    );
    assert_eq!(
        second.scope(chat(&http, &routes, &messages, None)).await,
        Err(Fail::NoRoute)
    );
    assert_eq!(relay.seen().len(), 1);
    assert_eq!(second.snapshot().admitted, 0);
    assert_eq!(batch.snapshot().denied, 1);
}

#[tokio::test]
async fn probe_is_send_and_isolated_from_other_tasks_and_unscoped_calls() {
    let refused = Relay::start([Reply::text("must not send")]).await;
    let allowed = Relay::start([Reply::text("allowed")]).await;
    let outside = Relay::start([Reply::text("unscoped")]).await;
    let first = Batch::new(0).case("refused", 1).unwrap();
    let second = Batch::new(1).case("allowed", 1).unwrap();
    let first_route = refused.route(Protocol::ChatCompletions);
    let second_route = allowed.route(Protocol::ChatCompletions);
    let first_probe = first.clone();
    let denied = tokio::spawn(async move {
        first_probe
            .scope(chat(&bounded_client(), &[first_route], &turn(), None))
            .await
    });
    let second_probe = second.clone();
    let accepted = tokio::spawn(async move {
        second_probe
            .scope(chat(&bounded_client(), &[second_route], &turn(), None))
            .await
    });
    assert_eq!(denied.await.unwrap(), Err(Fail::NoRoute));
    assert_eq!(accepted.await.unwrap(), Ok("allowed".into()));
    assert_eq!(
        chat(
            &bounded_client(),
            &[outside.route(Protocol::ChatCompletions)],
            &turn(),
            None
        )
        .await,
        Ok("unscoped".into())
    );
    assert!(refused.seen().is_empty());
    assert_eq!(allowed.seen().len(), 1);
    assert_eq!(outside.seen().len(), 1);
    assert_eq!(first.snapshot().denied, 1);
    assert_eq!(second.snapshot().requests.len(), 1);
}

#[tokio::test]
#[ignore = "requires an explicit synthetic tool-flow route and new report path"]
async fn knowledge_tool_flow_live() {
    let path = live::required("BILISTREAM_TOOL_FLOW_REPORT").unwrap();
    let result = live::execute(&path, fixtures::Group::Tools, live::route_from_env).await;
    assert!(
        result.is_ok(),
        "tool-flow evaluation failed: {:?}",
        result.err()
    );
}

#[tokio::test]
#[ignore = "requires an explicit synthetic uncertainty route and new report path"]
async fn knowledge_uncertainty_live() {
    let path = live::required("BILISTREAM_TOOL_FLOW_REPORT").unwrap();
    let result = live::execute(&path, fixtures::Group::Uncertainty, live::route_from_env).await;
    assert!(
        result.is_ok(),
        "uncertainty evaluation failed: {:?}",
        result.err()
    );
}

#[tokio::test]
#[ignore = "requires an explicit synthetic evidence-boundary route and new report path"]
async fn knowledge_evidence_boundary_live() {
    let path = live::required("BILISTREAM_TOOL_FLOW_REPORT").unwrap();
    let result = live::execute(&path, fixtures::Group::Evidence, live::route_from_env).await;
    assert!(
        result.is_ok(),
        "evidence-boundary evaluation failed: {:?}",
        result.err()
    );
}

#[tokio::test]
#[ignore = "requires an explicit synthetic search route and new report path; two requests maximum"]
async fn knowledge_search_bounded_live() {
    let path = live::required("BILISTREAM_TOOL_FLOW_REPORT").unwrap();
    let result = live::execute(&path, fixtures::Group::Search, live::route_from_env).await;
    assert!(
        result.is_ok(),
        "search evaluation failed: {:?}",
        result.err()
    );
}
