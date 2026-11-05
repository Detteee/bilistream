use super::*;
use axum::{body::Body, http::StatusCode, routing::get, Router};
use futures_util::{stream, StreamExt};
use std::sync::Arc;
use tokio::sync::Notify;

static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Fixture {
    directory: PathBuf,
    url: String,
    release: Arc<Notify>,
    server: tokio::task::JoinHandle<()>,
}

impl Fixture {
    async fn new() -> Self {
        crate::install_crypto_provider();
        let mut nonce = [0u8; 8];
        getrandom::fill(&mut nonce).unwrap();
        let directory = std::env::temp_dir().join(format!(
            "bilistream-download-test-{:x}",
            u64::from_le_bytes(nonce)
        ));
        std::fs::create_dir(&directory).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let release = Arc::new(Notify::new());
        let held = Arc::clone(&release);
        let app = Router::new()
            .route("/fixed", get(|| async { vec![b'x'; 1024] }))
            .route("/empty", get(|| async { "" }))
            .route(
                "/chunked",
                get(|| async {
                    Body::from_stream(stream::iter(
                        (0..4).map(|_| Ok::<_, io::Error>(vec![b'x'; 256])),
                    ))
                }),
            )
            .route(
                "/error",
                get(|| async { (StatusCode::BAD_GATEWAY, "failed") }),
            )
            .route(
                "/held",
                get(move || {
                    let held = Arc::clone(&held);
                    async move {
                        let first = stream::once(async { Ok::<_, io::Error>(vec![b'a'; 1024]) });
                        let last = stream::once(async move {
                            held.notified().await;
                            Ok::<_, io::Error>(vec![b'b'; 1024])
                        });
                        Body::from_stream(first.chain(last))
                    }
                }),
            );
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            directory,
            url,
            release,
            server,
        }
    }

    fn request(&self, route: &str) -> reqwest::RequestBuilder {
        reqwest::Client::new().get(format!("{}{route}", self.url))
    }

    fn file_count(&self) -> usize {
        std::fs::read_dir(&self.directory).unwrap().count()
    }

    async fn wait_for_bytes(&self) {
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if std::fs::read_dir(&self.directory)
                    .unwrap()
                    .flatten()
                    .any(|e| e.metadata().is_ok_and(|m| m.len() >= 1024))
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

#[tokio::test]
async fn streams_to_disk_before_response_finishes_and_publishes_only_complete_bytes() {
    let _serial = TEST_LOCK.lock().await;
    let fixture = Fixture::new().await;
    let directory = fixture.directory.clone();
    let request = fixture.request("/held");
    let work = tokio::spawn(async move {
        download_file_limited(request, &directory, "bin", 2048, Duration::from_secs(5)).await
    });
    fixture.wait_for_bytes().await;
    assert!(
        !work.is_finished(),
        "disk made progress while the source is still held"
    );
    fixture.release.notify_one();
    let file = work.await.unwrap().unwrap();
    assert_eq!(file.bytes(), 2048);
    let mut expected = vec![b'a'; 1024];
    expected.extend(vec![b'b'; 1024]);
    assert_eq!(std::fs::read(file.path()).unwrap(), expected);
    let published = fixture.directory.join("installed.exe");
    file.persist(&published).unwrap();
    assert_eq!(std::fs::read(published).unwrap(), expected);
    assert_eq!(fixture.file_count(), 1);
}

#[tokio::test]
async fn rejects_declared_and_streamed_excess_and_http_failure_without_leaving_a_file() {
    let _serial = TEST_LOCK.lock().await;
    let fixture = Fixture::new().await;
    for (route, limit) in [
        ("/fixed", 1023),
        ("/chunked", 1023),
        ("/error", 4096),
        ("/empty", 4096),
    ] {
        assert!(download_file_limited(
            fixture.request(route),
            &fixture.directory,
            "bin",
            limit,
            Duration::from_secs(3)
        )
        .await
        .is_err());
        assert_eq!(fixture.file_count(), 0, "partial file survived {route}");
    }
    for route in ["/fixed", "/chunked"] {
        let file = download_file_limited(
            fixture.request(route),
            &fixture.directory,
            "bin",
            1024,
            Duration::from_secs(3),
        )
        .await
        .unwrap();
        assert_eq!(file.bytes(), 1024);
        assert_eq!(std::fs::read(file.path()).unwrap(), vec![b'x'; 1024]);
        drop(file);
        assert_eq!(fixture.file_count(), 0);
    }
}

#[tokio::test]
async fn timeout_and_caller_cancellation_clean_pending_writes_before_releasing_admission() {
    let _serial = TEST_LOCK.lock().await;
    let fixture = Fixture::new().await;
    let error = download_file_limited(
        fixture.request("/held"),
        &fixture.directory,
        "bin",
        2048,
        Duration::from_millis(100),
    )
    .await
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert_eq!(fixture.file_count(), 0);
    let mut works = Vec::new();
    for _ in 0..2 {
        let request = fixture.request("/held");
        let directory = fixture.directory.clone();
        works.push(tokio::spawn(async move {
            download_file_limited(request, &directory, "bin", 2048, Duration::from_secs(5)).await
        }));
    }
    fixture.wait_for_bytes().await;
    tokio::task::yield_now().await;
    let error = download_file_limited(
        fixture.request("/fixed"),
        &fixture.directory,
        "bin",
        1024,
        Duration::from_secs(3),
    )
    .await
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    for work in works {
        work.abort();
        assert!(work.await.unwrap_err().is_cancelled());
    }
    tokio::time::timeout(Duration::from_secs(3), async {
        while fixture.file_count() != 0 || DOWNLOAD_SLOTS.available_permits() != 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(download_file_limited(
        fixture.request("/fixed"),
        &fixture.directory,
        "bin",
        1024,
        Duration::from_secs(3)
    )
    .await
    .is_ok());
}

#[tokio::test]
async fn explicit_cancellation_returns_only_after_partial_file_and_admission_are_released() {
    let _serial = TEST_LOCK.lock().await;
    let fixture = Fixture::new().await;
    let request = fixture.request("/held");
    let directory = fixture.directory.clone();
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let work = tokio::spawn(async move {
        download_file_limited_cancellable(
            request,
            &directory,
            "mp4",
            2048,
            tokio::time::Instant::now() + Duration::from_secs(5),
            async {
                let _ = receiver.await;
            },
        )
        .await
    });
    fixture.wait_for_bytes().await;
    assert_eq!(DOWNLOAD_SLOTS.available_permits(), 1);
    sender.send(()).unwrap();
    let error = work.await.unwrap().unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    // No polling: the explicit owner's return is the cleanup boundary.
    assert_eq!(fixture.file_count(), 0);
    assert_eq!(DOWNLOAD_SLOTS.available_permits(), 2);
    std::fs::remove_dir(&fixture.directory).unwrap();
}

#[tokio::test]
async fn truncated_response_is_not_a_complete_download() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let _serial = TEST_LOCK.lock().await;
    let fixture = Fixture::new().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0; 4096];
        assert!(socket.read(&mut request).await.unwrap() > 0);
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1024\r\nConnection: close\r\n\r\nshort")
            .await
            .unwrap();
    });
    let result = download_file_limited(
        reqwest::Client::new().get(url),
        &fixture.directory,
        "bin",
        2048,
        Duration::from_secs(3),
    )
    .await;
    server.await.unwrap();
    assert!(result.is_err());
    assert_eq!(fixture.file_count(), 0);
}

/// Invoked in its own process by the task's RAM probe. The fixture server is
/// external to this child, so its generated payload is not counted as client RSS.
#[tokio::test]
#[ignore = "isolated streaming memory probe; requires BILISTREAM_DOWNLOAD_PROBE_URL"]
async fn streaming_download_memory_probe() {
    crate::install_crypto_provider();
    let url = std::env::var("BILISTREAM_DOWNLOAD_PROBE_URL").unwrap();
    if std::env::var_os("BILISTREAM_DOWNLOAD_PROBE_BUFFERED").is_some() {
        let response = reqwest::Client::new().get(url).send().await.unwrap();
        let bytes = crate::plugins::http::response_bytes_limited(response, 256 * 1024 * 1024)
            .await
            .unwrap();
        eprintln!("buffered_bytes={}", std::hint::black_box(&bytes).len());
        return;
    }
    let directory = std::env::temp_dir();
    let result = download_file_limited(
        reqwest::Client::new().get(url),
        &directory,
        "probe",
        256 * 1024 * 1024,
        Duration::from_secs(30),
    )
    .await
    .unwrap();
    eprintln!("downloaded_bytes={}", result.bytes());
}
