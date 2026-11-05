//! Large payloads are streamed into operation-owned files, never a body Vec.
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::sync::Semaphore;

const WRITE_BUFFER_BYTES: usize = 64 * 1024;
static DOWNLOAD_SLOTS: Semaphore = Semaphore::const_new(2);

/// Only completed downloads escape the worker. Dropping one removes its file;
/// installers retain ownership until extraction/publication has finished.
#[derive(Debug)]
pub(crate) struct DownloadedFile {
    path: PathBuf,
    bytes: u64,
}

impl DownloadedFile {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Publish only a completed file. On failure the temporary file is removed
    /// and an existing destination is never deleted as an error workaround.
    #[cfg(any(windows, test))]
    pub(crate) fn persist(self, destination: &Path) -> io::Result<()> {
        std::fs::rename(&self.path, destination)
    }
}

impl Drop for DownloadedFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// The deadline includes request/transfer/file writes. A cancelled caller
/// signals the owning worker, which settles pending file IO before cleanup.
/// Admission is immediate: there is no queue retaining responses or bodies.
pub(crate) async fn download_file_limited(
    request: reqwest::RequestBuilder,
    directory: &Path,
    extension: &str,
    limit: u64,
    timeout: Duration,
) -> io::Result<DownloadedFile> {
    let (permit, path) = admit(directory, extension)?;
    let deadline = tokio::time::Instant::now() + timeout;
    let (mut sender, receiver) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let _permit = permit;
        let result = download_owned(request, path, limit, deadline, sender.closed()).await;
        // An undelivered completed result drops its own temporary file.
        let _ = sender.send(result);
    });
    receiver
        .await
        .map_err(|_| io::Error::other("下载工作线程已停止"))?
}

/// An enclosing operation owns its directory and must await this through file
/// IO settlement. Signal cancellation instead of dropping this future.
pub(crate) async fn download_file_limited_cancellable(
    request: reqwest::RequestBuilder,
    directory: &Path,
    extension: &str,
    limit: u64,
    deadline: tokio::time::Instant,
    cancelled: impl Future<Output = ()>,
) -> io::Result<DownloadedFile> {
    let (_permit, path) = admit(directory, extension)?;
    download_owned(request, path, limit, deadline, cancelled).await
}

fn admit(
    directory: &Path,
    extension: &str,
) -> io::Result<(tokio::sync::SemaphorePermit<'static>, PathBuf)> {
    let permit = DOWNLOAD_SLOTS
        .try_acquire()
        .map_err(|_| io::Error::new(io::ErrorKind::WouldBlock, "已有下载正在进行，请稍后重试"))?;
    if extension.is_empty() || !extension.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid download extension",
        ));
    }
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce).map_err(|_| io::Error::other("无法创建下载临时文件"))?;
    let name = nonce.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let path = directory.join(format!(".download-{name}.{extension}"));
    Ok((permit, path))
}

async fn download_owned(
    request: reqwest::RequestBuilder,
    path: PathBuf,
    limit: u64,
    deadline: tokio::time::Instant,
    cancel: impl Future<Output = ()>,
) -> io::Result<DownloadedFile> {
    tokio::pin!(cancel);
    let mut response = tokio::select! {
        biased;
        _ = &mut cancel => return Err(cancelled()),
        response = tokio::time::timeout_at(deadline, request.send()) => {
            response.map_err(|_| timed_out())?
                .map_err(|e| io::Error::other(e.without_url()))?
        }
    };
    if !response.status().is_success() {
        return Err(io::Error::other(format!(
            "下载失败：HTTP {}",
            response.status()
        )));
    }
    if response.content_length().is_some_and(|size| size > limit) {
        return Err(oversized());
    }
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    // The owning worker is never aborted; even an opening file must
    // finish before we can clean it up after caller cancellation.
    let mut file = options.open(&path).await?;
    let mut download = DownloadedFile { path, bytes: 0 };
    file.set_max_buf_size(WRITE_BUFFER_BYTES);
    let result = tokio::select! {
        biased;
        _ = &mut cancel => Err(cancelled()),
        result = tokio::time::timeout_at(deadline, async {
            while let Some(chunk) = response.chunk().await
                .map_err(|e| io::Error::other(e.without_url()))?
            {
                if chunk.len() as u64 > limit.saturating_sub(download.bytes) {
                    return Err(oversized());
                }
                for block in chunk.chunks(WRITE_BUFFER_BYTES) {
                    file.write_all(block).await?;
                }
                download.bytes += chunk.len() as u64;
            }
            if download.bytes == 0 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "下载文件为空"));
            }
            file.flush().await?;
            file.sync_all().await?;
            Ok(())
        }) => result.unwrap_or_else(|_| Err(timed_out())),
    };
    // Tokio file writes use blocking workers. Even after the async
    // waiter is cancelled, do not unlink a file still being written.
    let settled = file.flush().await;
    drop(file);
    result?;
    settled?;
    Ok(download)
}

fn oversized() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "下载文件超过容量上限")
}

fn timed_out() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "下载超时")
}

fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "下载已取消")
}

#[cfg(test)]
mod tests;
