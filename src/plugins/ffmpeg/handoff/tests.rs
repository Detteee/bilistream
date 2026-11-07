//! Real media fixtures. All inputs and outputs are local, and each media case
//! owns an isolated OS process so actual exec cannot affect the test runner.
mod rollback;

use super::*;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::{Child as StdChild, Command as StdCommand, Stdio};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

const FIXTURE: &str = "plugins::ffmpeg::handoff::tests::media_exec_fixture";
const DIRECTORY: &str = "BILISTREAM_MEDIA_FIXTURE_DIR";
const CAPSULE: &str = "BILISTREAM_MEDIA_FIXTURE_FD";
const SWITCH_OUTPUT: &str = "BILISTREAM_MEDIA_FIXTURE_SWITCH_OUTPUT";
const LAUNCH_INTENT: &str = "BILISTREAM_MEDIA_FIXTURE_LAUNCH_INTENT";

#[derive(Serialize, Deserialize)]
struct FixtureReport {
    main: u32,
    children: Vec<u32>,
    session: FfmpegSession,
    cache: Option<PathBuf>,
    at_ns: u64,
    capture: frame::Launch,
}

/// Test-only access to the actual launchers avoids internet source discovery;
/// both paths use the production supervisor, readers, cache, and stop behavior.
pub(crate) async fn start_local_media(
    piped: bool,
    cached: bool,
    output: String,
    playlist: String,
) -> FfmpegSession {
    let source = if piped {
        FfmpegSource::Piped(PipedIngest {
            program: "ffmpeg".into(),
            args: [
                "-nostdin",
                "-loglevel",
                "error",
                "-re",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=160x90:rate=20",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-tune",
                "zerolatency",
                "-threads",
                "1",
                "-g",
                "20",
                "-pix_fmt",
                "yuv420p",
                "-f",
                "mpegts",
                "pipe:1",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        })
    } else {
        FfmpegSource::HlsUrl(playlist)
    };
    let request = SpawnRequest {
        room_id: 1,
        rtmp_url_key: output,
        source,
        proxy: None,
        log_level: "error".into(),
        crop: None,
        identity: FfmpegStreamIdentity::new("local", "YT", "restart fixture", "restart-fixture")
            .with_history(FfmpegRunHistory::default()),
    };
    if std::env::var_os(LAUNCH_INTENT).is_some() {
        let store = crate::storage::global().unwrap();
        let mut config = crate::test_support::config("local", 0);
        config.cluster.enabled = false;
        config.history.enabled = false;
        store
            .write("config.json", serde_json::to_value(config).unwrap())
            .unwrap();
        crate::cluster::membership::Membership::new(store.clone())
            .initialize()
            .unwrap();
        let directory = PathBuf::from(std::env::var(DIRECTORY).unwrap());
        std::fs::write(
            directory.join("launch-store-root"),
            store
                .data_dir()
                .parent()
                .unwrap()
                .as_os_str()
                .as_encoded_bytes(),
        )
        .unwrap();
        stop_ffmpeg().await;
        set_manual_restart();
        let normal_request = || FfmpegRequest {
            rtmp_url: request.rtmp_url_key.clone(),
            rtmp_key: String::new(),
            source: request.source.clone(),
            proxy: request.proxy.clone(),
            log_level: request.log_level.clone(),
            crop: request.crop,
            cache: FfmpegCacheOptions {
                enabled: cached,
                latency_secs: 1,
            },
            identity: request.identity.clone(),
            room_id: request.room_id,
        };
        let registry = FFMPEG_SUPERVISOR.lock().await;
        let waiting = ffmpeg(normal_request());
        tokio::pin!(waiting);
        std::future::poll_fn(|context| {
            assert!(waiting.as_mut().poll(context).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        set_manual_restart();
        drop(registry);
        assert!(
            waiting.await.is_none(),
            "a newer intent must cancel waiting launch"
        );
        assert!(current_ffmpeg_session().await.is_none());
        assert!(was_manual_stop());
        assert!(was_manual_restart());
        let generation = stop_restart_generation();
        let session = ffmpeg(normal_request())
            .await
            .expect("normal admitted media launch");
        assert!(!was_manual_stop());
        assert!(!was_manual_restart());
        assert_eq!(stop_restart_generation(), generation);
        return session;
    }
    let mut registry = FFMPEG_SUPERVISOR.lock().await;
    if cached {
        spawn_cached_ffmpeg(&mut registry, request, 1).await;
    } else {
        spawn_direct_ffmpeg(&mut registry, request).await;
    }
    registry.as_ref().expect("local real FFmpeg launch").session
}

async fn report(directory: &std::path::Path, name: &str) -> FixtureReport {
    let registry = FFMPEG_SUPERVISOR.lock().await;
    let process = registry.as_ref().unwrap();
    let result = FixtureReport {
        main: std::process::id(),
        session: process.session,
        children: process
            .children
            .iter()
            .filter_map(|child| child.child.id())
            .chain(process.ingest.iter().filter_map(|child| child.0.id()))
            .collect(),
        cache: process.cache_dir.clone(),
        at_ns: linux::monotonic_ns().unwrap(),
        capture: process.capture,
    };
    std::fs::write(directory.join(name), serde_json::to_vec(&result).unwrap()).unwrap();
    result
}

async fn switch_adopted_session(directory: &std::path::Path, old: FfmpegSession) {
    let unrelated: linux::ProcessIdentity =
        serde_json::from_slice(&std::fs::read(directory.join("unrelated.json")).unwrap()).unwrap();
    let mut unrelated = ManagedChild::inherit(unrelated.pid, unrelated.start_ticks).unwrap();
    let before: FixtureReport =
        serde_json::from_slice(&std::fs::read(directory.join("after.json")).unwrap()).unwrap();
    let output = std::env::var(SWITCH_OUTPUT).unwrap();
    let playlist = std::env::var("BILISTREAM_MEDIA_FIXTURE_PLAYLIST").unwrap();

    // Only the new image needs configuration for the normal spawn admission.
    // The isolated test Store is neither copied nor part of this media fixture.
    let store = crate::storage::global().unwrap();
    let mut config = crate::test_support::config("local", 0);
    config.cluster.enabled = false;
    config.history.enabled = false;
    store
        .write("config.json", serde_json::to_value(config).unwrap())
        .unwrap();
    crate::cluster::membership::Membership::new(store.clone())
        .initialize()
        .unwrap();
    std::fs::write(
        directory.join("switch-store-root"),
        store
            .data_dir()
            .parent()
            .unwrap()
            .as_os_str()
            .as_encoded_bytes(),
    )
    .unwrap();
    let request = || FfmpegRequest {
        room_id: 1,
        rtmp_url: output.clone(),
        rtmp_key: String::new(),
        source: FfmpegSource::HlsUrl(playlist.clone()),
        proxy: None,
        log_level: "error".into(),
        crop: None,
        cache: FfmpegCacheOptions {
            enabled: true,
            latency_secs: 1,
        },
        identity: FfmpegStreamIdentity::new("local", "YT", "switch target", "switch-target"),
    };
    assert!(
        ffmpeg(request()).await.is_none(),
        "occupied session admitted a second publisher"
    );
    assert_eq!(current_ffmpeg_session().await, Some(old));
    assert!(transition_ffmpeg_session(old, async { true }).await);
    for pid in &before.children {
        assert!(
            linux::process_identity(*pid).is_err(),
            "old adopted child survived switch"
        );
    }
    assert!(!before.cache.unwrap().exists(), "old cache survived switch");
    assert!(unrelated.try_wait().unwrap().is_none());

    let replacement = ffmpeg(request()).await.expect("normal replacement launch");
    assert_ne!(replacement, old);
    let deadline = Instant::now() + Duration::from_secs(15);
    while LAST_PUSH_PROGRESS_TIME.load(Ordering::Relaxed) == 0
        || get_ffmpeg_speed().is_none_or(|speed| speed <= 0.0)
    {
        assert!(Instant::now() < deadline, "replacement did not publish");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let frame = FFMPEG_PUSH_FRAME.load(Ordering::Relaxed);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(FFMPEG_PUSH_FRAME.load(Ordering::Relaxed) > frame);
    {
        let registry = FFMPEG_SUPERVISOR.lock().await;
        let process = registry.as_ref().unwrap();
        assert_eq!(process.children.len(), 2);
        assert!(process.ingest.is_none());
        assert_eq!(
            process
                .children
                .iter()
                .filter(|child| matches!(child.log.role, ChildRole::Ffmpeg(FfmpegStatsRole::Push)))
                .count(),
            1
        );
        assert_eq!(
            process
                .children
                .iter()
                .filter(|child| matches!(child.log.role, ChildRole::Ffmpeg(FfmpegStatsRole::Cache)))
                .count(),
            1
        );
    }
    let switched = report(directory, "switched.json").await;
    let mut actual = std::fs::read_dir("/proc")
        .unwrap()
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .filter_map(|pid| linux::process_identity(pid).ok())
        .filter(|identity| identity.parent == std::process::id())
        .map(|identity| identity.pid)
        .collect::<Vec<_>>();
    let mut expected = switched.children.clone();
    expected.push(unrelated.id().unwrap());
    actual.sort_unstable();
    expected.sort_unstable();
    assert_eq!(
        actual, expected,
        "unexpected child or duplicate publisher after switch"
    );

    // This is the same ordinary-stop operation used by runtime graceful_shutdown.
    stop_ffmpeg().await;
    assert!(!is_ffmpeg_running().await);
    for pid in &switched.children {
        assert!(
            linux::process_identity(*pid).is_err(),
            "replacement survived ordinary stop"
        );
    }
    assert!(!switched.cache.unwrap().exists());
    assert!(
        unrelated.try_wait().unwrap().is_none(),
        "ordinary stop killed unrelated child"
    );
    std::fs::write(directory.join("switched-stopped"), b"true").unwrap();
    unrelated.kill().await.unwrap();
}

#[tokio::test]
#[ignore = "subprocess entry for real FFmpeg exec continuity"]
async fn media_exec_fixture() {
    let Ok(directory) = std::env::var(DIRECTORY) else {
        return;
    };
    let directory = PathBuf::from(directory);
    crate::AppState::new().install();
    if let Ok(fd) = std::env::var(CAPSULE) {
        frame::tests::assert_helper_cleaned(&directory);
        let fd: RawFd = fd.parse().unwrap();
        let snapshot: MediaSnapshot = linux::read_sealed(fd).unwrap();
        linux::inheritable(fd, false).unwrap();
        // Deliberately exceed pipe buffers/normal spawn scheduling while real
        // media keeps moving under the independent guardian.
        std::thread::sleep(Duration::from_millis(900));
        let adopted = adopt(&snapshot).await.unwrap();
        adopted.resume_readers().await.unwrap();
        adopted.await_progress().await.unwrap();
        adopted.complete().await.unwrap();
        report(&directory, "after.json").await;
        if std::env::var_os(SWITCH_OUTPUT).is_some() {
            switch_adopted_session(&directory, snapshot.session()).await;
            return;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
        stop_ffmpeg().await;
        assert!(!is_ffmpeg_running().await);
        std::fs::write(directory.join("stopped"), b"true").unwrap();
        return;
    }
    let mode = std::env::var("BILISTREAM_MEDIA_FIXTURE_MODE").unwrap();
    let output = std::env::var("BILISTREAM_MEDIA_FIXTURE_OUTPUT").unwrap();
    let playlist = std::env::var("BILISTREAM_MEDIA_FIXTURE_PLAYLIST").unwrap();
    let _unrelated = std::env::var_os(SWITCH_OUTPUT).map(|_| {
        let child = OwnedProcess(
            StdCommand::new("sleep")
                .arg("300")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let identity = linux::process_identity(child.0.id()).unwrap();
        std::fs::write(
            directory.join("unrelated.json"),
            serde_json::to_vec(&identity).unwrap(),
        )
        .unwrap();
        child
    });
    let session = start_local_media(
        mode.contains("pipe"),
        mode.contains("cache"),
        output,
        playlist,
    )
    .await;
    let started_limit = Instant::now() + Duration::from_secs(20);
    while LAST_PUSH_PROGRESS_TIME.load(Ordering::Relaxed) == 0
        || get_ffmpeg_speed().is_none_or(|speed| speed <= 0.0)
    {
        assert!(Instant::now() < started_limit, "real media did not start");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // Observe multiple complete 2s cache publication cycles after actual output
    // starts; startup buffering alone is not a representative cadence baseline.
    tokio::time::sleep(Duration::from_secs(6)).await;
    if std::env::var_os(rollback::SCENARIO).is_some() {
        rollback::exercise(&directory, session).await;
        return;
    }
    let capture = if mode.contains("cache") {
        Some(frame::tests::pending_capture(1, &directory).await)
    } else {
        None
    };
    let limit = Instant::now() + Duration::from_secs(10);
    let mut prepared = loop {
        let deadline = linux::monotonic_ns().unwrap() + 10_000_000_000;
        match prepare(session, deadline).await {
            Ok(prepared) => break prepared,
            Err(_) => {
                assert!(Instant::now() < limit, "real media never became stable");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    };
    if let Some(capture) = capture {
        capture.settled().await;
    }
    prepared.arm_guardian().await.unwrap();
    let capsule = linux::seal(&prepared.snapshot()).unwrap();
    report(&directory, "before.json").await;
    let final_guard = prepared.exec_guard().await.unwrap();
    let error = final_guard
        .run::<()>(|| {
            for fd in prepared
                .inherited_fds()
                .into_iter()
                .chain(std::iter::once(capsule.as_raw_fd()))
            {
                linux::inheritable(fd, true)?;
            }
            // Command::exec preserves PID, child parenthood and all allowlisted FDs.
            Err(StdCommand::new("/proc/self/exe")
                .args(["--exact", FIXTURE, "--ignored", "--nocapture"])
                .env(CAPSULE, capsule.as_raw_fd().to_string())
                .exec())
        })
        .unwrap_err();
    panic!("fixture exec failed: {error}");
}

struct OwnedProcess(StdChild);
impl Drop for OwnedProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(crate) struct LocalMedia {
    directory: PathBuf,
    producer: Option<OwnedProcess>,
    http_stop: Arc<AtomicBool>,
    http_thread: Option<std::thread::JoinHandle<()>>,
    pub(crate) playlist: String,
}

impl LocalMedia {
    pub(crate) fn new(directory: PathBuf, need_hls: bool) -> Self {
        std::fs::create_dir_all(&directory).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        if !need_hls {
            return Self {
                directory,
                producer: None,
                http_stop: stop,
                http_thread: None,
                playlist: String::new(),
            };
        }
        let playlist_path = directory.join("index.m3u8");
        let producer = OwnedProcess(
            StdCommand::new("ffmpeg")
                .args([
                    "-nostdin",
                    "-loglevel",
                    "error",
                    "-re",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=size=160x90:rate=20",
                    "-c:v",
                    "libx264",
                    "-preset",
                    "ultrafast",
                    "-tune",
                    "zerolatency",
                    "-threads",
                    "1",
                    "-g",
                    "20",
                    "-pix_fmt",
                    "yuv420p",
                    "-f",
                    "hls",
                    "-hls_time",
                    "1",
                    "-hls_list_size",
                    "30",
                    "-hls_flags",
                    "append_list+omit_endlist",
                    "-hls_segment_filename",
                ])
                .arg(directory.join("segment_%05d.ts"))
                .arg(&playlist_path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let limit = Instant::now() + Duration::from_secs(8);
        while !playlist_path.exists() {
            assert!(Instant::now() < limit, "local HLS producer did not publish");
            std::thread::sleep(Duration::from_millis(20));
        }
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let playlist = format!("http://{}/index.m3u8", server.local_addr().unwrap());
        server.set_nonblocking(true).unwrap();
        let serving_dir = directory.clone();
        let serving_stop = stop.clone();
        let thread = std::thread::spawn(move || {
            while !serving_stop.load(Ordering::Relaxed) {
                match server.accept() {
                    Ok((mut connection, _)) => {
                        connection
                            .set_read_timeout(Some(Duration::from_secs(1)))
                            .unwrap();
                        let mut request = [0u8; 4096];
                        let count = connection.read(&mut request).unwrap_or(0);
                        let request = String::from_utf8_lossy(&request[..count]);
                        let name = request
                            .split_whitespace()
                            .nth(1)
                            .unwrap_or("/")
                            .trim_start_matches('/');
                        let valid = !name.contains('/') && !name.contains("..") && name.len() < 100;
                        if let Ok(body) = if valid {
                            std::fs::read(serving_dir.join(name))
                        } else {
                            Err(io::Error::other("bad"))
                        } {
                            let _ = write!(connection, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                            let _ = connection.write_all(&body);
                        } else {
                            let _ = connection.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(2))
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            directory,
            producer: Some(producer),
            http_stop: stop,
            http_thread: Some(thread),
            playlist,
        }
    }
}

impl Drop for LocalMedia {
    fn drop(&mut self) {
        self.http_stop.store(true, Ordering::Relaxed);
        self.producer.take();
        if let Some(thread) = self.http_thread.take() {
            let _ = thread.join();
        }
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

#[derive(Default, Serialize)]
pub(crate) struct ReceiverSamples {
    pub(crate) connections: usize,
    pub(crate) reads: Vec<(u64, usize)>,
}

pub(crate) fn local_receiver() -> (
    String,
    Arc<StdMutex<ReceiverSamples>>,
    std::thread::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let target = format!("tcp://{}", listener.local_addr().unwrap());
    let samples = Arc::new(StdMutex::new(ReceiverSamples::default()));
    let record = samples.clone();
    let thread = std::thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(50);
        let mut connections: Vec<TcpStream> = Vec::new();
        loop {
            if let Ok((stream, _)) = listener.accept() {
                stream.set_nonblocking(true).unwrap();
                connections.push(stream);
                record.lock().unwrap().connections += 1;
            }
            let mut buffer = [0u8; 16384];
            let mut closed = false;
            for connection in &mut connections {
                match connection.read(&mut buffer) {
                    Ok(0) => closed = true,
                    Ok(count) => record
                        .lock()
                        .unwrap()
                        .reads
                        .push((linux::monotonic_ns().unwrap(), count)),
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                    Err(_) => closed = true,
                }
            }
            if closed || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    });
    (target, samples, thread)
}

#[test]
#[ignore = "requires local ffmpeg/libx264; executes four real-media image replacements"]
fn real_media_survives_exec_in_all_input_and_cache_modes() {
    for mode in ["direct", "direct-cache", "pipe", "pipe-cache"] {
        let root = std::env::temp_dir().join(format!(
            "bilistream-media-exec-{mode}-{}-{}",
            std::process::id(),
            linux::monotonic_ns().unwrap()
        ));
        let media = LocalMedia::new(root.join("source"), !mode.starts_with("pipe"));
        let (output, samples, receiver) = local_receiver();
        let mut child = OwnedProcess(
            StdCommand::new("/proc/self/exe")
                .args(["--exact", FIXTURE, "--ignored", "--nocapture"])
                .env(DIRECTORY, &root)
                .env("BILISTREAM_MEDIA_FIXTURE_MODE", mode)
                .env("BILISTREAM_MEDIA_FIXTURE_OUTPUT", output)
                .env("BILISTREAM_MEDIA_FIXTURE_PLAYLIST", &media.playlist)
                .env(LAUNCH_INTENT, "true")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::inherit())
                .spawn()
                .unwrap(),
        );
        let limit = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(status) = child.0.try_wait().unwrap() {
                assert!(status.success(), "{mode}: child fixture failed");
                break;
            }
            assert!(Instant::now() < limit, "{mode}: child fixture timed out");
            std::thread::sleep(Duration::from_millis(20));
        }
        receiver.join().unwrap();
        let before: FixtureReport =
            serde_json::from_slice(&std::fs::read(root.join("before.json")).unwrap()).unwrap();
        let after: FixtureReport =
            serde_json::from_slice(&std::fs::read(root.join("after.json")).unwrap()).unwrap();
        assert_eq!(before.main, after.main, "{mode}: main PID changed");
        assert_eq!(before.children, after.children, "{mode}: media PID changed");
        assert_eq!(before.session, after.session);
        assert_eq!(before.cache, after.cache);
        assert_eq!(before.capture, after.capture);
        assert_eq!(after.capture.room_id, 1);
        assert!(root.join("stopped").exists());
        let store_root = std::fs::read_to_string(root.join("launch-store-root")).unwrap();
        std::fs::remove_dir_all(store_root).unwrap();
        for pid in &after.children {
            assert!(
                linux::process_identity(*pid).is_err(),
                "{mode}: media child survived stop"
            );
        }
        if let Some(cache) = after.cache {
            assert!(!cache.exists(), "{mode}: cache not cleaned");
        }
        let record = samples.lock().unwrap();
        std::fs::write(
            root.join("receiver-samples.json"),
            serde_json::to_vec(&*record).unwrap(),
        )
        .unwrap();
        assert_eq!(record.connections, 1, "{mode}: output reconnected");
        let during = record
            .reads
            .iter()
            .filter(|(time, _)| *time >= before.at_ns && *time <= after.at_ns)
            .count();
        assert!(during >= 5, "{mode}: no actual media during exec");
        let baseline: Vec<_> = record
            .reads
            .iter()
            .filter(|(time, _)| *time < before.at_ns)
            .collect();
        let baseline_gap = baseline
            .windows(2)
            .map(|pair| pair[1].0 - pair[0].0)
            .max()
            .unwrap_or(0);
        let max_gap = record
            .reads
            .windows(2)
            .filter(|pair| {
                pair[1].0 >= before.at_ns.saturating_sub(1_000_000_000)
                    && pair[0].0 <= after.at_ns + 1_000_000_000
            })
            .map(|pair| pair[1].0 - pair[0].0)
            .max()
            .unwrap();
        println!(
            "{mode}: preserved {} media children, {} samples during exec, baseline gap {}ms, exec max gap {}ms",
            after.children.len(),
            during,
            baseline_gap / 1_000_000,
            max_gap / 1_000_000
        );
        // HLS publication has a real periodic baseline (about 700ms here).
        // Allow 250ms scheduling variation above that measured cadence, while
        // keeping an absolute 1s ceiling so a long input stall cannot pass.
        assert!(
            max_gap <= baseline_gap + 250_000_000 && max_gap <= 1_000_000_000,
            "{mode}: media gap {}ms across exec; baseline {}ms; samples {}",
            max_gap / 1_000_000,
            baseline_gap / 1_000_000,
            root.join("receiver-samples.json").display(),
        );
        drop(record);
        drop(media);
        // Keep only small local timing/identity reports for the AC audit. The
        // media producer, its files and the session's HLS cache are all gone.
        println!("{mode}: evidence {}", root.display());
    }
}

#[test]
#[ignore = "requires local ffmpeg/libx264; switches a genuinely adopted pipe/cache session"]
fn adopted_media_switches_once_and_ordinary_stop_preserves_unrelated_children() {
    let root = std::env::temp_dir().join(format!(
        "bilistream-media-switch-{}-{}",
        std::process::id(),
        linux::monotonic_ns().unwrap()
    ));
    let media = LocalMedia::new(root.join("source"), true);
    let (original_output, original_samples, original_receiver) = local_receiver();
    let (replacement_output, replacement_samples, replacement_receiver) = local_receiver();
    let mut fixture = OwnedProcess(
        StdCommand::new("/proc/self/exe")
            .args(["--exact", FIXTURE, "--ignored", "--nocapture"])
            .env(DIRECTORY, &root)
            .env("BILISTREAM_MEDIA_FIXTURE_MODE", "pipe-cache")
            .env("BILISTREAM_MEDIA_FIXTURE_OUTPUT", original_output)
            .env("BILISTREAM_MEDIA_FIXTURE_PLAYLIST", &media.playlist)
            .env(SWITCH_OUTPUT, replacement_output)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        if let Some(status) = fixture.0.try_wait().unwrap() {
            assert!(
                status.success(),
                "exec/switch fixture failed; evidence {}",
                root.display()
            );
            break;
        }
        assert!(Instant::now() < deadline, "exec/switch fixture timed out");
        std::thread::sleep(Duration::from_millis(20));
    }
    original_receiver.join().unwrap();
    replacement_receiver.join().unwrap();
    let read_report = |name| {
        serde_json::from_slice::<FixtureReport>(&std::fs::read(root.join(name)).unwrap()).unwrap()
    };
    let before = read_report("before.json");
    let adopted = read_report("after.json");
    let switched = read_report("switched.json");
    assert_eq!(before.main, adopted.main);
    assert_eq!(before.children, adopted.children);
    assert_eq!(before.session, adopted.session);
    assert_eq!(adopted.children.len(), 3);
    assert_eq!(switched.children.len(), 2);
    assert_ne!(adopted.session, switched.session);
    for pid in adopted.children.iter().chain(&switched.children) {
        assert!(linux::process_identity(*pid).is_err());
    }
    assert!(root.join("switched-stopped").exists());
    let original = original_samples.lock().unwrap();
    let replacement = replacement_samples.lock().unwrap();
    assert_eq!(original.connections, 1);
    assert_eq!(replacement.connections, 1);
    let during = original
        .reads
        .iter()
        .filter(|(at, _)| *at >= before.at_ns && *at <= adopted.at_ns)
        .count();
    assert!(during >= 5);
    assert!(
        replacement.reads.len() >= 10,
        "replacement output did not flow"
    );
    for (name, record) in [
        ("original-receiver.json", &*original),
        ("replacement-receiver.json", &*replacement),
    ] {
        std::fs::write(root.join(name), serde_json::to_vec(record).unwrap()).unwrap();
    }
    drop(original);
    drop(replacement);
    drop(media);
    let store = std::fs::read_to_string(root.join("switch-store-root")).unwrap();
    std::fs::remove_dir_all(store).unwrap();
    println!("pipe/cache adopted3 children -> HLS/cache2 children, one publisher and connection; unrelated child survived switch/stop; {during} exec samples; evidence {}", root.display());
}
