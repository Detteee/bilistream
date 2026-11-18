use super::*;
#[cfg(target_os = "linux")]
use crate::plugins::ffmpeg::{self, FfmpegStreamIdentity, PipedIngest, SpawnRequest};
use std::sync::Arc;
#[cfg(target_os = "linux")]
use tokio::sync::Semaphore;

struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).unwrap();
        let path = std::env::temp_dir().join(format!(
            "bilistream-frame-test-{:032x}",
            u128::from_le_bytes(random),
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn current() -> Current {
    Arc::new(|| true)
}

#[cfg(target_os = "linux")]
const HELPER_PID: &str = "BILISTREAM_FRAME_HELPER_PID";

/// Test binaries only, and used only by isolated subprocess fixtures. The
/// normal path still decodes authentic local TS in the separate pixel test.
#[cfg(target_os = "linux")]
pub(super) fn decoder_override(input: &Path) -> Option<(Command, Option<PathBuf>)> {
    let marker = PathBuf::from(std::env::var_os(HELPER_PID)?);
    std::fs::write(
        marker.with_extension("input"),
        input.as_os_str().as_encoded_bytes(),
    )
    .unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "plugins::subprocess::process_tests::subprocess_fixture",
            "--ignored",
            "--nocapture",
        ])
        .env("BILISTREAM_PROCESS_TEST", "sleep");
    Some((command, Some(marker)))
}

#[cfg(target_os = "linux")]
pub(crate) struct PendingCapture {
    task: tokio::task::JoinHandle<io::Result<Capture>>,
    pid: u32,
    input: PathBuf,
    permits: Arc<Semaphore>,
}

#[cfg(target_os = "linux")]
impl PendingCapture {
    pub(crate) async fn settled(self) {
        let result = self.task.await.unwrap();
        assert!(matches!(result, Err(ref error) if error.kind() == io::ErrorKind::Interrupted));
        assert!(
            crate::plugins::ffmpeg::handoff::linux::process_identity(self.pid).is_err(),
            "capture helper survived pause"
        );
        assert!(
            !self.input.exists(),
            "private sample survived owner cleanup"
        );
        assert_eq!(self.permits.available_permits(), 1);
    }

    async fn abort_waiter(self) {
        self.task.abort();
        assert!(matches!(self.task.await, Err(error) if error.is_cancelled()));
        tokio::time::timeout(Duration::from_secs(3), async {
            while self.input.exists() || self.permits.available_permits() == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(crate::plugins::ffmpeg::handoff::linux::process_identity(self.pid).is_err());
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn assert_helper_cleaned(directory: &Path) {
    let marker = directory.join("capture-helper.pid");
    if !marker.exists() {
        return;
    }
    let pid = std::fs::read_to_string(&marker)
        .unwrap()
        .parse::<u32>()
        .unwrap();
    let input = PathBuf::from(std::fs::read_to_string(marker.with_extension("input")).unwrap());
    assert!(
        crate::plugins::ffmpeg::handoff::linux::process_identity(pid).is_err(),
        "optional decoder inherited across exec"
    );
    assert!(!input.exists(), "optional sample file leaked across exec");
}

#[cfg(target_os = "linux")]
pub(crate) async fn pending_capture(room_id: u64, directory: &Path) -> PendingCapture {
    let Capture::Warming(known) = sample(room_id, None).await.unwrap() else {
        panic!("baseline expected");
    };
    tokio::time::sleep(Duration::from_millis(2200)).await;
    let marker = directory.join("capture-helper.pid");
    // Each caller is already an isolated test process; no production binary
    // contains this hook and no other capture is admitted in this fixture.
    std::env::set_var(HELPER_PID, &marker);
    let permits = Arc::new(Semaphore::new(1));
    let task = tokio::spawn(capture(
        CaptureRequest {
            room_id,
            known: Some(known),
            max_pixels: 32_000_000,
        },
        Instant::now() + CAPTURE_LIMIT,
        current(),
        std::future::pending(),
        permits.clone().try_acquire_owned().unwrap(),
    ));
    let deadline = Instant::now() + Duration::from_secs(3);
    let pid = loop {
        if let Ok(value) = std::fs::read_to_string(&marker) {
            if let Ok(pid) = value.parse::<u32>() {
                break pid;
            }
        }
        assert!(Instant::now() < deadline, "capture helper did not start");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    std::env::remove_var(HELPER_PID);
    let input = PathBuf::from(std::fs::read_to_string(marker.with_extension("input")).unwrap());
    assert!(input.exists());
    PendingCapture {
        task,
        pid,
        input,
        permits,
    }
}

#[test]
fn playlist_selects_only_last_complete_bounded_local_segment() {
    let playlist = "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:41\n#EXT-X-DISCONTINUITY-SEQUENCE:2\n#EXTINF:2.0,\nsegment_000041.ts\n#EXT-X-DISCONTINUITY\n#EXTINF:3.0,\nsegment_000042.ts\n";
    let segment = parse_playlist(playlist).unwrap();
    assert_eq!(
        (
            segment.name.as_str(),
            segment.sequence,
            segment.discontinuity
        ),
        ("segment_000042.ts", 42, 3)
    );
    for bad in [
        playlist.replace("segment_000042.ts", "../segment_000042.ts"),
        playlist.replace(
            "segment_000042.ts",
            "https://example.invalid/segment_000042.ts",
        ),
        playlist.replace("#EXTINF:3.0,", "#EXTINF:11.0,"),
        playlist.replace("#EXTINF:3.0,", "#EXTINF:NaN,"),
        playlist.replace("segment_000042.ts", "segment_000043.ts"),
        format!("{playlist}#EXTINF:2.0,\n"),
        playlist.trim_end().to_owned(),
    ] {
        assert!(parse_playlist(&bad).is_err(), "accepted {bad}");
    }
    let directory = Directory::new();
    std::fs::write(directory.0.join("index.m3u8"), playlist).unwrap();
    std::fs::write(directory.0.join("segment_999999.ts"), b"writer partial").unwrap();
    assert_eq!(latest_segment(&directory.0).unwrap().sequence, 42);
    let slid =
        parse_playlist("#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:43\n#EXTINF:2.0,\nsegment_000043.ts\n")
            .unwrap();
    assert!(slid.sequence > segment.sequence);
    assert!(slid.discontinuity < segment.discontinuity);
}

#[test]
fn copied_input_is_private_complete_bounded_and_survives_cache_removal() {
    let directory = Directory::new();
    let source = directory.0.join("segment_000001.ts");
    let bytes = vec![7u8; COPY_BLOCK * 2 + 1];
    std::fs::write(&source, &bytes).unwrap();
    let segment = Segment {
        name: "segment_000001.ts".into(),
        sequence: 1,
        discontinuity: 0,
    };
    let copy = copy_segment(
        &directory.0,
        &segment,
        Instant::now() + CAPTURE_LIMIT,
        &AtomicBool::new(false),
        &current(),
    )
    .unwrap();
    assert_ne!(copy.path, source);
    std::fs::remove_file(&source).unwrap();
    assert_eq!(std::fs::read(&copy.path).unwrap(), bytes);
    let private = copy.path.clone();
    drop(copy);
    assert!(!private.exists());
    let file = std::fs::File::create(&source).unwrap();
    file.set_len(MAX_SEGMENT_BYTES + 1).unwrap();
    assert!(copy_segment(
        &directory.0,
        &segment,
        Instant::now() + CAPTURE_LIMIT,
        &AtomicBool::new(false),
        &current()
    )
    .is_err());
    assert!(copy_segment(
        &directory.0,
        &segment,
        Instant::now() + CAPTURE_LIMIT,
        &AtomicBool::new(true),
        &current()
    )
    .is_err());
}

#[cfg(unix)]
#[test]
fn playlist_and_segments_refuse_symlinks() {
    let directory = Directory::new();
    let target = directory.0.join("actual");
    std::fs::write(&target, b"external").unwrap();
    let link = directory.0.join("segment_000001.ts");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert!(regular_file(&link).is_err());
}

#[tokio::test]
async fn cancellation_settles_file_worker_before_returning() {
    let (signal, caller) = oneshot::channel();
    let (_restart, restart) = watch::channel(false);
    let mut cancellation = Cancellation { caller, restart };
    let (started, ready) = oneshot::channel();
    let (release, held) = std::sync::mpsc::channel();
    let task = tokio::spawn(async move {
        file_work(
            Instant::now() + CAPTURE_LIMIT,
            &mut cancellation,
            &current(),
            move |_stopped| {
                let _ = started.send(());
                held.recv().unwrap();
                Ok(())
            },
        )
        .await
    });
    ready.await.unwrap();
    drop(signal);
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(!task.is_finished());
    release.send(()).unwrap();
    assert_eq!(
        task.await.unwrap().unwrap_err().kind(),
        io::ErrorKind::Interrupted
    );
}

/// Actual local producer/cache/reader; callers must isolate process globals and
/// stop this exact session. No external media, credentials or test-only pixels.
#[cfg(target_os = "linux")]
pub(crate) async fn start_local_cache(
    room_id: u64,
    crop: Option<(u32, u32, u32, u32)>,
    output: PathBuf,
) -> FfmpegSession {
    let source = ffmpeg::FfmpegSource::Piped(PipedIngest {
        program: "ffmpeg".into(),
        args: [
            "-nostdin",
            "-v",
            "error",
            "-re",
            "-f",
            "lavfi",
            "-i",
            "color=c=red:size=160x90:rate=20,drawbox=x=80:y=0:w=80:h=90:color=blue:t=fill",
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
    });
    let request = SpawnRequest {
        room_id,
        rtmp_url_key: output.to_string_lossy().into_owned(),
        source,
        proxy: None,
        log_level: "error".into(),
        crop,
        identity: FfmpegStreamIdentity::new("local", "YT", "frame fixture", "frame-fixture")
            .with_episode_id(Some("episode-one")),
    };
    let session = {
        let mut registry = FFMPEG_SUPERVISOR.lock().await;
        assert!(registry.is_none());
        ffmpeg::spawn_cached_ffmpeg(&mut registry, request, 1).await;
        registry.as_ref().unwrap().session
    };
    if tokio::time::timeout(Duration::from_secs(15), async {
        while ticket(room_id).is_err() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .is_err()
    {
        ffmpeg::stop_ffmpeg_session(session).await;
        panic!("fixture publisher never ready");
    }
    session
}

#[cfg(target_os = "linux")]
async fn sample(room_id: u64, known: Option<FrameCursor>) -> io::Result<Capture> {
    capture(
        CaptureRequest {
            room_id,
            known,
            max_pixels: 32_000_000,
        },
        Instant::now() + CAPTURE_LIMIT,
        current(),
        std::future::pending(),
        Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap(),
    )
    .await
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "isolated subprocess entry for real cache capture and resource lifecycle"]
async fn cache_capture_fixture() {
    if std::env::var("BILISTREAM_FRAME_FIXTURE").as_deref() != Ok("run") {
        return;
    }
    let directory = Directory::new();
    let session =
        start_local_cache(99, Some((80, 90, 80, 0)), directory.0.join("output.flv")).await;
    use futures_util::FutureExt;
    let result = std::panic::AssertUnwindSafe(async {
        let at = crate::storage::now();
        let (origin, progress_at) = relay_origin(99, at).unwrap();
        assert_eq!(origin.node_id, "local");
        assert_eq!(origin.source.episode_id.as_deref(), Some("episode-one"));
        assert!(progress_at <= at);
        assert!(relay_origin(100, at).is_none());
        assert!(relay_origin(99, 0).is_none());
        assert!(relay_origin(99, u64::MAX).is_none());
        let mut cfg = crate::test_support::config("local", 0);
        cfg.cluster.enabled = false;
        cfg.bililive.room = 99;
        let mut selected = crate::cluster::ClusterStreamIdentity {
            platform: "YT".into(),
            channel_name: "frame fixture".into(),
            channel_id: "frame-fixture".into(),
            stream_id: Some("episode-one".into()),
            title: Some("LTK 正赛前讨论".into()),
        };
        assert!(crate::cluster::local_may_push(&cfg, Some(selected.clone())));
        let frozen = crate::notify::relay_context::capture(&cfg, 99, at).unwrap();
        selected.stream_id = Some("episode-two".into());
        selected.title = Some("下一个赛事".into());
        assert!(crate::cluster::local_may_push(&cfg, Some(selected)));
        assert!(crate::notify::relay_context::capture(&cfg, 99, at).is_none());
        assert_eq!(frozen.title, "LTK 正赛前讨论");
        assert_eq!(frozen.source.stream_id.as_deref(), Some("episode-one"));
        assert!(
            sample(100, None).await.is_err(),
            "different destination room accepted"
        );
        let Capture::Warming(baseline) = sample(99, None).await.unwrap() else {
            panic!("first sample must warm");
        };
        assert_eq!(baseline.crop, Some((80, 90, 80, 0)));
        let unchanged = sample(99, Some(baseline.clone())).await.unwrap();
        assert!(matches!(unchanged, Capture::Unchanged(_)));
        let before = ffmpeg::FFMPEG_PUSH_FRAME.load(Ordering::Relaxed);
        let mut known = baseline;
        let samples = if std::env::var("BILISTREAM_FRAME_PROBE").as_deref() == Ok("1") {
            4
        } else {
            1
        };
        for _ in 0..samples {
            tokio::time::sleep(Duration::from_secs(if samples == 4 { 15 } else { 3 })).await;
            let started = Instant::now();
            let Capture::Ready(frame) = sample(99, Some(known)).await.unwrap() else {
                panic!("new completed segment missing");
            };
            assert_eq!(frame.cursor.session, session);
            assert_eq!(
                frame.origin.source.episode_id.as_deref(),
                Some("episode-one")
            );
            let image = image::load_from_memory(&frame.jpeg).unwrap().into_rgb8();
            let center = image.get_pixel(image.width() / 2, image.height() / 2);
            assert!(
                center[2] > 200 && center[0] < 30 && center[1] < 30,
                "wrong actual crop: {center:?}"
            );
            assert!(
                (i64::from(frame.width) * 90 - i64::from(frame.height) * 80).abs() <= 90,
                "aspect rounding exceeded one pixel"
            );
            eprintln!(
                "capture: {}ms {} bytes {}x{}",
                started.elapsed().as_millis(),
                frame.jpeg.len(),
                frame.width,
                frame.height
            );
            known = frame.cursor;
        }
        assert!(
            ffmpeg::FFMPEG_PUSH_FRAME.load(Ordering::Relaxed) > before,
            "capture prevented push progress"
        );

        // Holding the registry is a nonwaiting refusal, never a queued frame job.
        let registry = FFMPEG_SUPERVISOR.lock().await;
        assert!(!is_current(&known));
        assert!(relay_origin(99, crate::storage::now()).is_none());
        drop(registry);
        assert!(is_current(&known));

        pending_capture(99, &directory.0).await.abort_waiter().await;

        // A held optional worker cannot block ordinary stop, and restart must wait
        // for that same owner to settle rather than inheriting it through exec.
        let (flight, mut restart) = admit().unwrap();
        let pause = tokio::spawn(pause_for_restart(Instant::now() + Duration::from_secs(3)));
        restart.changed().await.unwrap();
        assert!(*restart.borrow());
        assert!(admit().is_err());
        assert!(!pause.is_finished());
        tokio::time::timeout(Duration::from_secs(2), ffmpeg::stop_ffmpeg_session(session))
            .await
            .unwrap();
        assert!(!is_current(&known));
        assert!(relay_origin(99, crate::storage::now()).is_none());
        drop(flight);
        let pause = pause.await.unwrap().unwrap();
        assert!(admit().is_err());
        drop(pause);
        let (flight, _) = admit().unwrap();
        drop(flight);
    })
    .catch_unwind()
    .await;
    ffmpeg::stop_ffmpeg_session(session).await;
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires local ffmpeg/libx264; actual cache launcher and crop"]
async fn actual_cache_frame_and_lifecycle() {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "plugins::ffmpeg::frame::tests::cache_capture_fixture",
            "--ignored",
            "--nocapture",
        ])
        .env("BILISTREAM_FRAME_FIXTURE", "run");
    let output = crate::plugins::subprocess::command_output_with_timeout(
        command,
        Duration::from_secs(85),
        "cache fixture",
    )
    .await
    .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    eprintln!("{}", String::from_utf8_lossy(&output.stderr));
}
