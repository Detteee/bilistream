use super::{Error, LoadedReference};
use crate::ai_usage::{Attempt, ContextSnapshot, ModelSnapshot, Outcome, Protocol, UsageContext};
use crate::notify::{config, llm::live, media, store::LlmProvider};
use base64::Engine;
use serde_json::Value;
use std::time::Duration;
use tokio::time::{timeout_at, Instant};

const MAX_RESPONSE_BYTES: usize = 12 * 1024 * 1024;
const MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

fn endpoint(provider: &LlmProvider, editing: bool) -> Result<reqwest::Url, Error> {
    if !config::llm_base_url_allowed(&provider.base_url) || !provider.is_set() {
        return Err(Error::Unavailable);
    }
    let base = provider.base_url.trim_end_matches('/');
    let version = if base.ends_with("/v1") { "" } else { "/v1" };
    let method = if editing { "edits" } else { "generations" };
    reqwest::Url::parse(&format!("{base}{version}/images/{method}")).map_err(|_| Error::Unavailable)
}

fn output_url(value: &str, endpoint: &reqwest::Url) -> Result<reqwest::Url, Error> {
    let url = reqwest::Url::parse(value).map_err(|_| Error::Provider)?;
    if url.origin() != endpoint.origin()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || value.len() > 4096
    {
        return Err(Error::Provider);
    }
    Ok(url)
}

async fn output(
    http: &reqwest::Client,
    endpoint: &reqwest::Url,
    response: &Value,
) -> Result<Vec<u8>, Error> {
    let data = response
        .get("data")
        .and_then(Value::as_array)
        .ok_or(Error::Provider)?;
    let [image] = data.as_slice() else {
        return Err(Error::Provider);
    };
    let bytes = if let Some(encoded) = image.get("b64_json").and_then(Value::as_str) {
        if encoded.len() > MAX_OUTPUT_BYTES.div_ceil(3) * 4 {
            return Err(Error::Capacity);
        }
        base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .map_err(|_| Error::Provider)?
    } else {
        let url = output_url(
            image
                .get("url")
                .and_then(Value::as_str)
                .ok_or(Error::Provider)?,
            endpoint,
        )?;
        let response = http.get(url).send().await.map_err(|_| Error::Provider)?;
        if !response.status().is_success() {
            return Err(Error::Provider);
        }
        crate::plugins::http::response_bytes_limited(response, MAX_OUTPUT_BYTES)
            .await
            .map_err(|_| Error::Provider)?
    };
    if bytes.is_empty() || bytes.len() > MAX_OUTPUT_BYTES {
        return Err(Error::Capacity);
    }
    if !matches!(
        image::guess_format(&bytes),
        Ok(image::ImageFormat::Png | image::ImageFormat::Jpeg)
    ) {
        return Err(Error::Provider);
    }
    Ok(bytes)
}

pub(super) async fn generate(
    provider: &LlmProvider,
    model: &str,
    prompt: &str,
    references: Vec<LoadedReference>,
    deadline: Instant,
    current: &live::Guard,
    context: UsageContext,
) -> Result<Vec<u8>, Error> {
    let endpoint = endpoint(provider, !references.is_empty())?;
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(120))
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .build()
        .map_err(|_| Error::Unavailable)?;
    let summary = serde_json::json!({"prompt":prompt,"reference_count":references.len()});
    let mut request = http
        .post(endpoint.clone())
        .bearer_auth(provider.api_key.as_str());
    if references.is_empty() {
        request = request.json(&serde_json::json!({
            "model":model,"prompt":prompt,"n":1,"size":"1024x1024",
            "quality":"low"
        }));
    } else {
        let multiple = references.len() > 1;
        let mut form = reqwest::multipart::Form::new()
            .text("model", model.to_owned())
            .text("prompt", prompt.to_owned())
            .text("n", "1")
            .text("size", "1024x1024")
            .text("quality", "low");
        for reference in references {
            let part = reqwest::multipart::Part::bytes(reference.pixels.bytes)
                .file_name(reference.id)
                .mime_str(reference.pixels.mime)
                .map_err(|_| Error::ReferenceUnavailable)?;
            form = form.part(if multiple { "image[]" } else { "image" }, part);
        }
        request = request.multipart(form);
    }
    if !current() || Instant::now() >= deadline {
        return Err(Error::Revoked);
    }
    let mut attempt = Attempt::begin(
        context,
        ModelSnapshot::new(&provider.id, model, Protocol::Images, 0),
        ContextSnapshot::from_request(Protocol::Images, &summary),
    );
    let response = timeout_at(deadline, request.send()).await;
    let response = match response {
        Ok(Ok(response)) => response,
        Ok(Err(error)) => {
            attempt.finish(
                if error.is_timeout() {
                    Outcome::Timeout
                } else {
                    Outcome::TransportError
                },
                None,
            );
            return Err(Error::Provider);
        }
        Err(_) => {
            attempt.finish(Outcome::Timeout, None);
            return Err(Error::Provider);
        }
    };
    let status = response.status().as_u16();
    if !response.status().is_success() {
        if let Ok(Ok(bytes)) = timeout_at(
            deadline,
            crate::plugins::http::response_bytes_limited(response, MAX_RESPONSE_BYTES),
        )
        .await
        {
            if let Ok(value) = serde_json::from_slice(&bytes) {
                attempt.observe_response(&value);
            }
        }
        attempt.finish(Outcome::HttpError, Some(status));
        return Err(Error::Provider);
    }
    let body = timeout_at(
        deadline,
        crate::plugins::http::response_bytes_limited(response, MAX_RESPONSE_BYTES),
    )
    .await;
    let body = match body {
        Ok(Ok(body)) => body,
        _ => {
            attempt.finish(Outcome::InvalidResponse, Some(status));
            return Err(Error::Provider);
        }
    };
    let body: Value = match serde_json::from_slice(&body) {
        Ok(body) => body,
        Err(_) => {
            attempt.finish(Outcome::InvalidResponse, Some(status));
            return Err(Error::Provider);
        }
    };
    attempt.observe_response(&body);
    if !current() {
        attempt.finish(Outcome::Retired, Some(status));
        return Err(Error::Revoked);
    }
    let bytes = match timeout_at(deadline, output(&http, &endpoint, &body)).await {
        Ok(Ok(bytes)) => bytes,
        _ => {
            attempt.finish(Outcome::InvalidResponse, Some(status));
            return Err(Error::Provider);
        }
    };
    let decoded = media::run_admitted_until(deadline, std::future::pending::<()>(), move || {
        media::decode_rgba(&bytes).map(|_| bytes)
    })
    .await;
    let Ok(Some(bytes)) = decoded else {
        attempt.finish(Outcome::InvalidResponse, Some(status));
        return Err(Error::Provider);
    };
    if !current() {
        attempt.finish(Outcome::Retired, Some(status));
        return Err(Error::Revoked);
    }
    attempt.finish(Outcome::Success, Some(status));
    Ok(bytes)
}
