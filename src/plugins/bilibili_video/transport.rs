use std::future::Future;
use std::io;
use tokio::time::Instant;

pub(super) fn get(url: reqwest::Url) -> io::Result<reqwest::RequestBuilder> {
    Ok(crate::plugins::http::public_media_client()?
        .get(url)
        .header(reqwest::header::USER_AGENT, super::USER_AGENT)
        .header(reqwest::header::REFERER, super::REFERER))
}

pub(super) fn http_error(error: reqwest::Error) -> io::Error {
    io::Error::other(error.without_url())
}

/// For HTTP/in-memory work only, never a future owning a child process.
pub(super) async fn within<T>(
    deadline: Instant,
    cancelled: impl Future<Output = ()>,
    work: impl Future<Output = io::Result<T>>,
) -> io::Result<T> {
    tokio::select! {
        biased;
        _ = cancelled => Err(io::Error::new(io::ErrorKind::Interrupted, "B站视频解析已取消")),
        result = tokio::time::timeout_at(deadline, work) => {
            result.unwrap_or_else(|_| Err(io::Error::new(io::ErrorKind::TimedOut, "B站视频解析超时")))
        }
    }
}
