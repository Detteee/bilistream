//! Real publishers keep their original ownership when preparation cannot exec.
use super::*;

pub(super) const SCENARIO: &str = "BILISTREAM_MEDIA_ROLLBACK_CASE";

async fn readers() -> (usize, Vec<RawFd>) {
    let registry = FFMPEG_SUPERVISOR.lock().await;
    let process = registry
        .as_ref()
        .expect("original media session disappeared");
    let mut descriptors = process
        .tasks
        .1
        .iter()
        .map(|reader| reader.fd.as_raw_fd())
        .collect::<Vec<_>>();
    descriptors.sort_unstable();
    // The original cache-startup task has completed after publishing begins;
    // only the live reader/cache/timeout tasks require restoration.
    let active = process
        .tasks
        .0
        .iter()
        .filter(|task| !task.is_finished())
        .count();
    (active, descriptors)
}

pub(super) async fn exercise(directory: &std::path::Path, session: FfmpegSession) {
    let original = report(directory, "before.json").await;
    let ownership = readers().await;
    let frame = FFMPEG_PUSH_FRAME.load(Ordering::Relaxed);
    let sequence = PUSH_STATS_SEQUENCE.load(Ordering::Acquire);
    let deadline = linux::monotonic_ns().unwrap() + 10_000_000_000;
    let mut prepared = prepare(session, deadline).await.unwrap();
    assert!(
        FFMPEG_SUPERVISOR
            .lock()
            .await
            .as_ref()
            .unwrap()
            .tasks
            .0
            .is_empty(),
        "old tasks were not cancelled and joined"
    );
    let scenario = std::env::var(SCENARIO).unwrap();
    let guardian = if scenario == "guardian-unavailable" {
        // The isolated helper's test entry exits before reading its config or
        // sending Armed. Exercise the production error path and explicit rollback.
        assert!(prepared.arm_guardian().await.is_err());
        assert!(prepared.snapshot.guardian.is_none());
        prepared.rollback().await.unwrap();
        None
    } else {
        assert_eq!(scenario, "cancel-armed");
        prepared.arm_guardian().await.unwrap();
        let guardian = prepared.snapshot.guardian.as_ref().unwrap().pid;
        tokio::time::sleep(Duration::from_millis(900)).await;
        // Cancellation uses PreparedMedia::Drop, with no test-side recovery call.
        drop(prepared);
        Some(guardian)
    };
    let limit = Instant::now() + Duration::from_secs(5);
    loop {
        let registry = FFMPEG_SUPERVISOR.lock().await;
        let process = registry
            .as_ref()
            .expect("rollback killed original publishers");
        let complete = process.session == session
            && process.restart_guardian.is_none()
            && process.tasks.0.len() == ownership.0
            && PUSH_STATS_SEQUENCE.load(Ordering::Acquire) > sequence
            && FFMPEG_PUSH_FRAME.load(Ordering::Relaxed) > frame;
        drop(registry);
        if complete {
            break;
        }
        assert!(
            Instant::now() < limit,
            "rollback failed to restore readers/progress"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        readers().await,
        ownership,
        "reader ownership duplicated or changed"
    );
    if let Some(guardian) = guardian {
        assert!(
            linux::process_identity(guardian).is_err(),
            "reclaimed guardian was not reaped"
        );
    }
    let resumed_frame = FFMPEG_PUSH_FRAME.load(Ordering::Relaxed);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(FFMPEG_PUSH_FRAME.load(Ordering::Relaxed) > resumed_frame);
    assert_eq!(readers().await, ownership);
    let after = report(directory, "after.json").await;
    assert_eq!(original.children, after.children);
    assert_eq!(original.session, after.session);
    std::fs::write(
        directory.join("reader-ownership.json"),
        serde_json::to_vec(&serde_json::json!({
            "original_tasks": ownership.0,
            "restored_tasks": readers().await.0,
            "reader_descriptors": ownership.1.len(),
            "frame_before": frame,
            "frame_after": FFMPEG_PUSH_FRAME.load(Ordering::Relaxed),
            "stats_before": sequence,
            "stats_after": PUSH_STATS_SEQUENCE.load(Ordering::Acquire),
        }))
        .unwrap(),
    )
    .unwrap();
    stop_ffmpeg().await;
    assert!(!is_ffmpeg_running().await);
    for pid in original.children {
        assert!(linux::process_identity(pid).is_err());
    }
    assert!(!original.cache.unwrap().exists());
    std::fs::write(directory.join("stopped"), b"true").unwrap();
}

#[test]
#[ignore = "requires local ffmpeg/libx264; real preparation failure and cancellation rollback"]
fn original_readers_recover_after_guardian_failure_and_armed_cancellation() {
    for scenario in ["guardian-unavailable", "cancel-armed"] {
        let root = std::env::temp_dir().join(format!(
            "bilistream-media-rollback-{scenario}-{}-{}",
            std::process::id(),
            linux::monotonic_ns().unwrap()
        ));
        let media = LocalMedia::new(root.join("source"), false);
        let (output, samples, receiver) = local_receiver();
        let mut command = StdCommand::new("/proc/self/exe");
        command
            .args(["--exact", FIXTURE, "--ignored", "--nocapture"])
            .env(DIRECTORY, &root)
            .env("BILISTREAM_MEDIA_FIXTURE_MODE", "pipe-cache")
            .env("BILISTREAM_MEDIA_FIXTURE_OUTPUT", output)
            .env("BILISTREAM_MEDIA_FIXTURE_PLAYLIST", "")
            .env(SCENARIO, scenario)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        if scenario == "guardian-unavailable" {
            command.env("BILISTREAM_GUARDIAN_TEST_PREARM_FAILURE", "true");
        }
        let mut fixture = OwnedProcess(command.spawn().unwrap());
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(status) = fixture.0.try_wait().unwrap() {
                assert!(
                    status.success(),
                    "{scenario}: fixture failed; evidence {}",
                    root.display()
                );
                break;
            }
            assert!(Instant::now() < deadline, "{scenario}: fixture timed out");
            std::thread::sleep(Duration::from_millis(20));
        }
        receiver.join().unwrap();
        let before: FixtureReport =
            serde_json::from_slice(&std::fs::read(root.join("before.json")).unwrap()).unwrap();
        let after: FixtureReport =
            serde_json::from_slice(&std::fs::read(root.join("after.json")).unwrap()).unwrap();
        assert_eq!(before.main, after.main);
        assert_eq!(before.children, after.children);
        assert_eq!(before.session, after.session);
        let record = samples.lock().unwrap();
        assert_eq!(record.connections, 1, "{scenario}: publisher reconnected");
        let during = record
            .reads
            .iter()
            .filter(|(at, _)| *at >= before.at_ns && *at <= after.at_ns)
            .count();
        assert!(
            during >= 10,
            "{scenario}: output did not continue through rollback"
        );
        let max_gap = record
            .reads
            .windows(2)
            .filter(|pair| pair[1].0 >= before.at_ns && pair[0].0 <= after.at_ns)
            .map(|pair| pair[1].0 - pair[0].0)
            .max()
            .unwrap();
        assert!(
            max_gap <= 1_000_000_000,
            "{scenario}: rollback interrupted output"
        );
        std::fs::write(
            root.join("receiver-samples.json"),
            serde_json::to_vec(&*record).unwrap(),
        )
        .unwrap();
        drop(record);
        drop(media);
        println!("{scenario}: original3 media children/readers restored, one connection, {during} rollback samples, max gap {}ms; evidence {}", max_gap/1_000_000, root.display());
    }
}
