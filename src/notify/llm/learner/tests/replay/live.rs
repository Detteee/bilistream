use super::*;
use std::fs::{File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};

pub(super) struct Report {
    file: File,
    current: Value,
}

impl Report {
    fn create(path: &str) -> io::Result<Self> {
        if path.trim().is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "report_path_required",
            ));
        }
        let file = OpenOptions::new().write(true).create_new(true).open(path)?;
        let mut report = Self {
            file,
            current: json!({"report_version":2,"status":"running","cases":[]}),
        };
        report.write(&report.current.clone())?;
        Ok(report)
    }

    pub(super) fn write(&mut self, value: &Value) -> io::Result<()> {
        let bytes = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&bytes)?;
        self.file.set_len(bytes.len() as u64)?;
        self.file.sync_all()?;
        self.current = value.clone();
        Ok(())
    }
}

impl Drop for Report {
    fn drop(&mut self) {
        if self.current["status"] == "running" {
            let mut failed = self.current.clone();
            failed["status"] = json!("execution_failed");
            failed["error"] = json!("run_interrupted_before_completion");
            let _ = self.write(&failed);
        }
    }
}

pub(super) async fn execute(
    path: &str,
    configure: impl FnOnce() -> Result<(Route, String), String>,
) -> Result<Value, String> {
    let mut output =
        Report::create(path).map_err(|error| format!("report_preflight:{:?}", error.kind()))?;
    let (route, selected) = match configure() {
        Ok(configuration) => configuration,
        Err(error) => {
            output.write(&json!({"report_version":2,"status":"execution_failed","error":error,"cases":[]}))
                .map_err(|error|format!("report_write:{:?}",error.kind()))?;
            return Err(error);
        }
    };
    Ok(replay(Some(route), Some(output), Some(&selected)).await)
}

pub(super) fn required(name: &str) -> Result<String, String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| format!("live replay unavailable: {name} is required"))
}

pub(super) fn route_from_env() -> Result<Route, String> {
    let endpoint = required("BILISTREAM_LEARNING_REPLAY_ENDPOINT")?;
    let model_id = required("BILISTREAM_LEARNING_REPLAY_MODEL")?;
    let key = required("BILISTREAM_LEARNING_REPLAY_KEY")?;
    let provider_json = std::env::var("BILISTREAM_LEARNING_REPLAY_PROVIDER_JSON").ok();
    let mut provider: Provider = match provider_json.as_deref() {
        Some(raw) => {
            serde_json::from_str(raw).map_err(|_| "invalid_replay_provider_json".to_string())?
        }
        None => Provider::default(),
    };
    if let Ok(raw) = std::env::var("BILISTREAM_LEARNING_REPLAY_PROTOCOL") {
        let protocol = serde_json::from_value(json!(raw))
            .map_err(|_| "invalid_replay_protocol".to_string())?;
        if provider_json.is_some() && provider.protocol != protocol {
            return Err("replay_protocol_conflict".into());
        }
        provider.protocol = protocol;
    }
    let model: LlmModel = match std::env::var("BILISTREAM_LEARNING_REPLAY_MODEL_JSON") {
        Ok(raw) => {
            serde_json::from_str(&raw).map_err(|_| "invalid_replay_model_json".to_string())?
        }
        Err(_) => LlmModel {
            id: model_id.clone(),
            max_tokens: 2048,
            ..Default::default()
        },
    };
    if model.id != model_id {
        return Err("replay_model_id_conflict".into());
    }
    let route = Route::new(
        &provider,
        store::LlmProvider::new("replay-evaluation", &endpoint, &key),
        model,
    );
    if route.wire().is_none() {
        return Err("invalid_replay_route".into());
    }
    Ok(route)
}

pub(super) fn route_report(route: &Route) -> Value {
    json!({"protocol":route.protocol,"auth":route.auth,"thinking_format":route.thinking,
        "model":route.model,"effective_max_tokens":route.model.max_tokens.clamp(768,2048),
        "search_enabled":false,"window_model_attempt_limit":MAX_MODEL_ATTEMPTS,"window_input_character_limit":WINDOW_INPUT_CHARACTER_LIMIT,
        "extraction_input_character_limit":MODEL_INPUT_CHARACTER_LIMIT,"review_input_character_limit":REVIEW_INPUT_CHARACTER_LIMIT,
        "window_deadline_seconds":20,"raw_model_response_captured":false})
}

pub(super) fn entry_report(store: &Store, entry: &learning::Entry, seed: Option<&String>) -> Value {
    let sources = entry
        .value
        .evidence_ids
        .iter()
        .map(|source_id| learning::evidence(store, source_id))
        .collect::<Result<Vec<_>, _>>();
    let leaves = sources
        .as_ref()
        .ok()
        .map(|sources| learning::source_leaves(store, sources));
    json!({"key":seed.cloned().unwrap_or_else(||format!("new:{}:{}",entry.value.topic,entry.value.predicate)),
        "id":entry.id,"revision":entry.revision,"batch_id":entry.batch_id,"kind":entry.value.kind,
        "topic":entry.value.topic,"predicate":entry.value.predicate,"text":entry.value.text,
        "context":entry.value.context,"status":entry.value.status,"audience":audience_label(&entry.value.audience),
        "audience_detail":entry.value.audience,"valid_from":entry.value.valid_from,"expires_at":entry.value.expires_at,
        "seeded":seed.is_some(),"source_count":entry.value.evidence_ids.len(),"evidence_ids":entry.value.evidence_ids,
        "evidence":sources.as_ref().ok(),"evidence_error":sources.as_ref().err().map(ToString::to_string),
        "source_leaves":leaves.as_ref().and_then(|result|result.as_ref().ok()),
        "source_leaves_error":leaves.as_ref().and_then(|result|result.as_ref().err()).map(ToString::to_string)})
}

pub(super) fn batch_report(batch: &learning::Batch) -> Value {
    json!({"id":batch.draft.id,"revision":batch.revision,"captured_at":batch.draft.captured_at,
        "cursor":batch.draft.cursor,"source":batch.draft.guard.source,"domain":batch.draft.guard.domain,
        "usage_batch_id":batch.draft.usage_batch_id,"usage":batch.usage,"usage_complete":batch.usage_complete,
        "results":batch.results,"finished_at":batch.finished_at,"complete":batch.complete(),"unfinished":batch.unfinished(),
        "candidates":batch.draft.candidates,"evidence":batch.draft.evidence})
}

#[tokio::test]
async fn report_preflight_refuses_before_route_or_http_and_preserves_existing_report() {
    let temp = TestStore::new("replay-preflight");
    let occupied = temp.0.join("existing.json");
    std::fs::write(&occupied, b"existing evidence").unwrap();
    let relay = Relay::start(Vec::new()).await;
    for path in [
        "".to_string(),
        " ".into(),
        occupied.to_string_lossy().into_owned(),
        temp.0.to_string_lossy().into_owned(),
        temp.0
            .join("missing-parent/report.json")
            .to_string_lossy()
            .into_owned(),
    ] {
        let result = execute(&path, || {
            Ok((relay.routes()[0].clone(), "curated_paraphrase".into()))
        })
        .await;
        assert!(result.is_err(), "{path}");
        assert!(relay.state.seen.lock().unwrap().is_empty());
    }
    assert_eq!(std::fs::read(occupied).unwrap(), b"existing evidence");
}

#[test]
fn report_retains_progress_and_marks_interrupted_runs_failed() {
    let temp = TestStore::new("replay-progress");
    let path = temp.0.join("progress.json");
    {
        let mut output = Report::create(path.to_str().unwrap()).unwrap();
        let initial: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(initial["status"], "running");
        output
            .write(
                &json!({"report_version":2,"status":"running","active_case":"next",
            "cases":[{"id":"finished","execution_errors":[]}]}),
            )
            .unwrap();
    }
    let result: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(result["status"], "execution_failed");
    assert_eq!(result["cases"][0]["id"], "finished");
    assert_eq!(result["active_case"], "next");
}

#[tokio::test]
async fn live_failure_preserves_actual_batch_and_source_evidence_without_route_secrets() {
    let temp = TestStore::new("replay-live-failure");
    let path = temp.0.join("failure.json");
    let relay = Relay::start(vec![json!("invalid extraction")]).await;
    let report = execute(path.to_str().unwrap(), || {
        Ok((relay.routes()[0].clone(), "same_community_recall".into()))
    })
    .await
    .unwrap();
    assert_eq!(report["status"], "execution_failed");
    assert_eq!(report["cases"][0]["model_attempts"], 1);
    assert!(!report["cases"][0]["execution_errors"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(report["cases"][0]["batches"][0]["evidence"]
        .as_array()
        .is_some_and(|items| !items.is_empty()));
    let saved = std::fs::read_to_string(path).unwrap();
    assert!(!saved.contains(&relay.base));
    assert!(!saved.contains("test-key"));
    assert_eq!(serde_json::from_str::<Value>(&saved).unwrap(), report);
}

#[tokio::test]
async fn live_report_preserves_legitimate_candidate_without_claiming_semantic_success() {
    let temp = TestStore::new("replay-live-candidate");
    let path = temp.0.join("candidate.json");
    let corpus: Corpus = serde_json::from_str(FIXTURE).unwrap();
    let case = corpus
        .cases
        .iter()
        .find(|case| case.id == "unknown_nickname_stays_candidate")
        .unwrap();
    let relay = Relay::start(vec![response_for(&case.windows[0])]).await;
    let report = execute(path.to_str().unwrap(), || {
        Ok((relay.routes()[0].clone(), case.id.clone()))
    })
    .await
    .unwrap();
    assert_eq!(report["status"], "completed");
    assert_eq!(report["semantic_accuracy"], Value::Null);
    let entry = &report["cases"][0]["entries"][0];
    assert_eq!(entry["status"], "candidate");
    assert_eq!(entry["predicate"], "unresolved_alias");
    assert_eq!(entry["context"], "昵称出现但没有确定解释");
    assert_eq!(
        entry["source_leaves"][0]["source"]["message_id"],
        "unknown_nickname_stays_candidate-0-0"
    );
    assert!(entry["source_leaves"][0]["excerpt"]
        .as_str()
        .unwrap()
        .contains("还没有人确认"));
    assert_eq!(entry["audience_detail"]["kind"], "community");
    assert_eq!(
        report["cases"][0]["windows"][0]["result"]["status"],
        "completed"
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(path).unwrap()).unwrap(),
        report
    );
}

#[tokio::test]
async fn unresolved_public_review_is_visible_even_when_learner_returns_ok() {
    for outcome in [
        json!("invalid review"),
        json!({"reviews":[],"external_claims":[]}),
    ] {
        let temp = TestStore::new("replay-live-review");
        let path = temp.0.join("review.json");
        let relay = Relay::start(vec![
            response(
                "testgame 银灯指本群周五练习",
                None,
                "testgame 本群说银灯就是周五一起练习",
            ),
            outcome.clone(),
        ])
        .await;
        let report = execute(path.to_str().unwrap(), || {
            Ok((relay.routes()[0].clone(), "same_community_recall".into()))
        })
        .await
        .unwrap();
        assert_eq!(
            report["cases"][0]["windows"][0]["result"]["status"],
            "completed"
        );
        assert_eq!(report["status"], "execution_failed");
        assert_eq!(report["cases"][0]["model_attempts"], 2);
        assert_eq!(
            report["cases"][0]["unresolved_public_reviews"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(report["cases"][0]["execution_errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|error| error == "public_review_unresolved"));
        if outcome.is_object() {
            assert_eq!(report["cases"][0]["batches"].as_array().unwrap().len(), 2);
        }
    }
}

#[tokio::test]
async fn completed_public_review_is_not_confused_with_retired_or_uncertain_claims() {
    for decision in ["accept", "uncertain", "reject"] {
        let temp = TestStore::new("replay-live-reviewed");
        let path = temp.0.join("reviewed.json");
        let relay = Relay::start(vec![
            response(
                "testgame 银灯指本群周五练习",
                None,
                "testgame 本群说银灯就是周五一起练习",
            ),
            reviewed(decision),
        ])
        .await;
        let report = execute(path.to_str().unwrap(), || {
            Ok((relay.routes()[0].clone(), "same_community_recall".into()))
        })
        .await
        .unwrap();
        assert_eq!(report["status"], "completed", "{decision}: {report}");
        assert_eq!(report["cases"][0]["model_attempts"], 2);
        assert!(report["cases"][0]["unresolved_public_reviews"]
            .as_array()
            .unwrap()
            .is_empty());
        let entries = report["cases"][0]["entries"].as_array().unwrap();
        assert!(entries.iter().any(|entry| entry["status"] == "retracted"));
        if decision == "uncertain" {
            assert!(entries
                .iter()
                .any(|entry| entry["status"] == "candidate" && entry["audience"] == "global"));
        }
    }
}

#[tokio::test]
async fn learning_meter_distinguishes_http_failure_from_invalid_success_body() {
    crate::install_crypto_provider();
    let corpus: Corpus = serde_json::from_str(FIXTURE).unwrap();
    let case = corpus
        .cases
        .iter()
        .find(|case| case.id == "same_community_recall")
        .unwrap();
    for (status, outcome) in [
        (axum::http::StatusCode::BAD_GATEWAY, "http_error"),
        (axum::http::StatusCode::OK, "invalid_response"),
    ] {
        let app = Router::new().route(
            "/chat/completions",
            post(move || async move {
                (
                    status,
                    Json(
                        json!({"choices":[{"message":{"content":""},"finish_reason":"length"}],
                "usage":{"prompt_tokens":90,"completion_tokens":64,"total_tokens":154,
                    "completion_tokens_details":{"reasoning_tokens":64}}}),
                    ),
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let route = Route::new(
            &Provider::default(),
            store::LlmProvider::new("replay-eval", &endpoint, "test-key"),
            LlmModel {
                id: "replay-meter".into(),
                max_tokens: 2048,
                ..Default::default()
            },
        );
        let result = evaluate(case, Some(&route)).await;
        server.abort();
        assert_eq!(result["learning_attempts"].as_array().unwrap().len(), 1);
        let attempt = &result["learning_attempts"][0];
        assert_eq!(attempt["purpose"], "learning");
        assert_eq!(attempt["outcome"], outcome);
        assert_eq!(attempt["http_status"], status.as_u16());
        assert_eq!(attempt["usage"]["output_tokens"], 64);
        assert_eq!(attempt["usage"]["reasoning_tokens"], 64);
        assert_eq!(attempt["finish_reason"], Value::Null);
        assert_eq!(result["learning_attempt_events_dropped"], 0);
    }
}
