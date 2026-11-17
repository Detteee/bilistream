//! Anonymous result-page reads. Callers own exact search-result admission;
//! this module owns every transport restriction, independently of caller HTTP.

use super::{clip, readable, transport, user_agent, PageError, PAGE_BODY_LIMIT, PAGE_CHARS};

pub(super) fn allowed_url(raw: &str) -> Option<reqwest::Url> {
    if raw
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace() || matches!(ch, '<' | '>'))
    {
        return None;
    }
    let url = reqwest::Url::parse(raw).ok()?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let host = url.host_str()?.trim_end_matches('.');
    // Literal IPs bypass reqwest's DNS resolver, so deny them at this boundary.
    if host
        .trim_matches(['[', ']'])
        .parse::<std::net::IpAddr>()
        .is_ok()
        || !host.contains('.')
        || host.eq_ignore_ascii_case("localhost")
        || host.to_ascii_lowercase().ends_with(".localhost")
        || host.to_ascii_lowercase().ends_with(".local")
    {
        return None;
    }
    Some(url)
}

pub(super) async fn read(
    raw: &str,
    #[cfg(test)] test_origin: Option<&reqwest::Url>,
) -> Result<String, PageError> {
    let started = std::time::Instant::now();
    let result = read_inner(
        raw,
        #[cfg(test)]
        test_origin,
    )
    .await;
    tracing::info!(
        tool = "read_page",
        outcome = result
            .as_ref()
            .map(|_| "ok")
            .unwrap_or_else(|error| error.code()),
        elapsed_ms = started.elapsed().as_millis() as u64,
        chars = result
            .as_ref()
            .map(|text| text.chars().count())
            .unwrap_or(0),
        "网页读取结束"
    );
    result
}

async fn read_inner(
    raw: &str,
    #[cfg(test)] test_origin: Option<&reqwest::Url>,
) -> Result<String, PageError> {
    let url = allowed_url(raw);
    #[cfg(test)]
    let url = match test_origin {
        Some(origin) => {
            let candidate = reqwest::Url::parse(raw).map_err(|_| PageError::NotAllowed)?;
            if candidate.origin() == origin.origin()
                && candidate.username().is_empty()
                && candidate.password().is_none()
            {
                Some(candidate)
            } else {
                url
            }
        }
        None => url,
    };
    let url = url.ok_or(PageError::NotAllowed)?;
    let client = transport::client(true).map_err(|_| PageError::Unreachable)?;
    let response = client
        .get(url)
        .header(reqwest::header::USER_AGENT, user_agent())
        .header(
            reqwest::header::ACCEPT,
            "text/html,application/xhtml+xml,text/plain;q=0.9",
        )
        .send()
        .await
        .map_err(|error| {
            if error.is_timeout() {
                PageError::Timeout
            } else {
                PageError::Unreachable
            }
        })?;
    if response.status() != reqwest::StatusCode::OK {
        return Err(PageError::Unreachable);
    }
    let mime = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .ok_or(PageError::UnsupportedType)?;
    if !matches!(
        mime.as_str(),
        "text/html" | "application/xhtml+xml" | "text/plain"
    ) {
        return Err(PageError::UnsupportedType);
    }
    let bytes = crate::plugins::http::response_bytes_limited(response, PAGE_BODY_LIMIT)
        .await
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::InvalidData {
                PageError::TooLarge
            } else {
                PageError::Unreachable
            }
        })?;
    let body = String::from_utf8_lossy(&bytes);
    let text = if mime == "text/plain" {
        body.into_owned()
    } else {
        readable(&body)
    };
    if text.trim().is_empty() {
        return Err(PageError::Unreachable);
    }
    Ok(clip(text, PAGE_CHARS))
}

#[cfg(test)]
mod tests;
