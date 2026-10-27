//! `GET {base}/models`: what a relay says it can serve.
//!
//! The panel's 「获取可用模型」 button asks this instead of making the operator
//! type model ids from memory. Two rules keep it honest and harmless:
//!
//! * the request is authenticated exactly like a reply
//!   ([`super::complete::auth_headers`]), so the list and the reply cannot
//!   disagree about whether a key works;
//! * nothing here is logged or echoed: a probe returns ids, or one coarse
//!   reason.

use std::time::Duration;

use reqwest::header::{ACCEPT, USER_AGENT};
use serde_json::{json, Value};

use super::complete::auth_headers;
use crate::notify::config::{Auth, Protocol};

/// A person is waiting in front of a dialog; the reply path's 25 s is for the
/// model, not for a list.
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);
/// Generous for a few hundred ids, small enough that a wrong URL cannot stream
/// a web page into memory.
const BODY_LIMIT: usize = 512 * 1024;
/// Everything past this is a catalog we cannot present anyway.
pub const MAX_MODELS: usize = 500;

/// Why a probe failed, in the only two words the panel can act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeError {
    /// The relay said no: 401/403, or a provider-specific auth code.
    Rejected,
    /// DNS, TLS, timeout, 5xx, or a body that is not a model list.
    Unreachable,
}

impl ProbeError {
    pub fn code(self) -> &'static str {
        match self {
            Self::Rejected => "models_unauthorized",
            Self::Unreachable => "models_unreachable",
        }
    }
}

/// One model as the picker shows it: the id it sends, plus what to call it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedModel {
    pub id: String,
    pub name: String,
}

/// Ask `base_url` for its model list. The caller has already decided which key
/// to use and has validated the URL with `config::llm_base_url_allowed`.
pub async fn probe(
    http: &reqwest::Client,
    base_url: &str,
    protocol: Protocol,
    auth: Auth,
    key: &str,
) -> Result<Vec<ListedModel>, ProbeError> {
    let Some(headers) = auth_headers(protocol, auth, key) else {
        return Err(ProbeError::Rejected);
    };
    let base = base_url.trim().trim_end_matches('/');
    for path in paths(protocol) {
        let reply = match http
            .get(format!("{base}{path}"))
            .headers(headers.clone())
            .header(ACCEPT, "application/json")
            .header(USER_AGENT, user_agent())
            .timeout(PROBE_TIMEOUT)
            .send()
            .await
        {
            Ok(reply) => reply,
            // A dead host is not going to answer the second path either.
            Err(_) => return Err(ProbeError::Unreachable),
        };
        match reply.status() {
            status if status.is_success() => {
                let bytes = reply.bytes().await.map_err(|_| ProbeError::Unreachable)?;
                if bytes.len() > BODY_LIMIT {
                    return Err(ProbeError::Unreachable);
                }
                let body: Value =
                    serde_json::from_slice(&bytes).map_err(|_| ProbeError::Unreachable)?;
                return Ok(parse(&body));
            }
            reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN => {
                return Err(ProbeError::Rejected);
            }
            // 404/405 means "this box uses the other convention"; anything
            // else is worth reporting but not worth a second guess.
            status
                if status == reqwest::StatusCode::NOT_FOUND
                    || status == reqwest::StatusCode::METHOD_NOT_ALLOWED => {}
            _ => return Err(ProbeError::Unreachable),
        }
    }
    Err(ProbeError::Unreachable)
}

/// Relays disagree about whether `/v1` belongs in the base url they were given
/// (our presets stop at the host, most third-party relays include it). Try the
/// form their protocol usually wants first, then the other one.
fn paths(protocol: Protocol) -> &'static [&'static str] {
    match protocol {
        Protocol::AnthropicMessages => &["/v1/models", "/models"],
        Protocol::ChatCompletions | Protocol::Responses => &["/models", "/v1/models"],
    }
}

/// OpenAI-style `{"data":[{"id":…}]}`, Anthropic's `{"data":[…]}`, a bare
/// `{"models":[…]}`, or a plain array of strings. Deduped by id and sorted, so
/// the dialog's order does not depend on the relay's mood.
pub fn parse(body: &Value) -> Vec<ListedModel> {
    let rows = body
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| body.get("models").and_then(Value::as_array))
        .or_else(|| body.as_array())
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut out: Vec<ListedModel> = rows.iter().filter_map(one).collect();
    out.sort_by(|left, right| left.id.cmp(&right.id));
    out.dedup_by(|left, right| left.id == right.id);
    out.truncate(MAX_MODELS);
    out
}

fn one(row: &Value) -> Option<ListedModel> {
    match row {
        // Some relays answer with ids only; the id is then the name.
        Value::String(id) => {
            let id = id.trim();
            (!id.is_empty()).then(|| ListedModel {
                id: id.to_string(),
                name: id.to_string(),
            })
        }
        Value::Object(map) => {
            let id = map.get("id").and_then(Value::as_str)?.trim();
            if id.is_empty() {
                return None;
            }
            let name = ["display_name", "name", "title"]
                .iter()
                .filter_map(|key| map.get(*key).and_then(Value::as_str))
                .map(str::trim)
                .find(|name| !name.is_empty())
                .unwrap_or(id);
            Some(ListedModel {
                id: id.to_string(),
                name: name.to_string(),
            })
        }
        _ => None,
    }
}

/// The response body the panel reads.
pub fn view(models: Vec<ListedModel>) -> Value {
    json!({
        "models": models
            .into_iter()
            .map(|model| json!({ "id": model.id, "name": model.name }))
            .collect::<Vec<_>>(),
    })
}

fn user_agent() -> &'static str {
    concat!("bilistream/", env!("CARGO_PKG_VERSION"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_openai_list_keeps_the_ids_and_their_display_names() {
        let body = json!({"data": [
            {"id": "deepseek-v4.1-flash", "display_name": "DeepSeek-V4.1-Flash"},
            {"id": "glm-5.3-flash"},
        ]});
        assert_eq!(
            parse(&body),
            vec![
                ListedModel {
                    id: "deepseek-v4.1-flash".into(),
                    name: "DeepSeek-V4.1-Flash".into(),
                },
                ListedModel {
                    id: "glm-5.3-flash".into(),
                    name: "glm-5.3-flash".into(),
                },
            ]
        );
    }

    #[test]
    fn a_flat_id_list_still_lists_something() {
        let body = json!({"models": ["a", "b"]});
        assert_eq!(parse(&body).len(), 2);
        let body = json!(["b", "a", "a"]);
        let models = parse(&body);
        assert_eq!(models.len(), 2, "重复的 id 只留一个");
        assert_eq!(models[0].id, "a");
    }

    #[test]
    fn a_body_without_models_is_an_empty_list_not_a_panic() {
        assert!(parse(&json!({"error": "nope"})).is_empty());
        assert!(parse(&json!(null)).is_empty());
        assert!(parse(&json!({"data": [{"name": "no id"}]})).is_empty());
    }

    /// A relay that answers `/models` and records what it was asked.
    async fn relay(auth_ok: bool) -> (String, tokio::sync::mpsc::Receiver<String>) {
        crate::install_crypto_provider();
        use axum::{http::StatusCode, response::IntoResponse, routing::get, Router};
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let tx = std::sync::Arc::new(tokio::sync::Mutex::new(tx));
        let app = Router::new().route(
            "/v1/models",
            get(move |headers: axum::http::HeaderMap| {
                let tx = std::sync::Arc::clone(&tx);
                async move {
                    let seen = headers
                        .get("authorization")
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    let _ = tx.lock().await.send(seen).await;
                    if !auth_ok {
                        return (StatusCode::UNAUTHORIZED, "{}").into_response();
                    }
                    (
                        StatusCode::OK,
                        r#"{"data":[{"id":"b"},{"id":"a","display_name":"A"}]}"#,
                    )
                        .into_response()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{address}/v1"), rx)
    }

    #[tokio::test]
    async fn a_probe_lists_the_ids_and_authenticates_like_a_reply() {
        let (base, mut seen) = relay(true).await;
        let models = probe(
            &reqwest::Client::builder().no_proxy().build().unwrap(),
            &base,
            Protocol::ChatCompletions,
            Auth::Auto,
            "sk-test",
        )
        .await
        .expect("a healthy relay lists its models");
        assert_eq!(models[0].id, "a", "按 id 排序，面板顺序稳定");
        assert_eq!(models[1].id, "b");
        assert_eq!(seen.recv().await.unwrap(), "Bearer sk-test");
    }

    #[tokio::test]
    async fn a_rejected_key_is_rejected_not_retried() {
        let (base, _seen) = relay(false).await;
        let error = probe(
            &reqwest::Client::builder().no_proxy().build().unwrap(),
            &base,
            Protocol::AnthropicMessages,
            Auth::Auto,
            "sk-test",
        )
        .await
        .expect_err("401 是密钥被拒");
        assert_eq!(error, ProbeError::Rejected);
        assert_eq!(error.code(), "models_unauthorized");
    }

    #[test]
    fn both_ways_of_writing_the_base_url_are_tried() {
        // Anthropic relays put models under /v1 even when the base stops at the
        // host; OpenAI-style relays usually already include it.
        assert_eq!(paths(Protocol::AnthropicMessages)[0], "/v1/models");
        assert_eq!(paths(Protocol::ChatCompletions)[0], "/models");
        assert!(paths(Protocol::ChatCompletions).contains(&"/v1/models"));
        assert!(paths(Protocol::Responses).contains(&"/v1/models"));
    }

    #[test]
    fn the_view_is_what_the_panel_reads() {
        let view = view(vec![ListedModel {
            id: "m".into(),
            name: "模型".into(),
        }]);
        assert_eq!(view["models"][0]["id"], "m");
        assert_eq!(view["models"][0]["name"], "模型");
    }
}
