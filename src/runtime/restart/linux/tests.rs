//! Isolated process fixtures drive the actual coordinator and exec boundary.
//! All media/receivers are local and no provider credentials are required.
use super::*;
use crate::plugins::ffmpeg::handoff::tests::{local_receiver, start_local_media, LocalMedia};
use crate::runtime as rt;
use rusqlite::Connection;
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::PermissionsExt;

const FIXTURE: &str = "runtime::restart::linux::tests::restart_process";
const ROOT: &str = "BILISTREAM_RESTART_FIXTURE_ROOT";
const MODE: &str = "BILISTREAM_RESTART_FIXTURE_MODE";

fn pinned(path: &Path) -> PinnedCandidate {
    let file = File::open(path).unwrap();
    let metadata = file.metadata().unwrap();
    PinnedCandidate {
        file,
        device: metadata.dev(),
        inode: metadata.ino(),
    }
}

#[test]
fn exit_zero_is_not_a_capability_and_uninstalled_inode_is_rejected() {
    let result = preflight_candidate(Path::new("/bin/true"));
    assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::Unsupported));
    assert!(pinned(Path::new("/bin/true")).installed().is_err());
}

#[test]
fn failed_exec_keeps_original_descriptor_flags_and_does_not_leak_owners() {
    let root = std::env::temp_dir().join(format!(
        "bilistream-exec-error-{}",
        os::monotonic_ns().unwrap()
    ));
    fs::create_dir_all(&root).unwrap();
    let invalid_exe = root.join("invalid");
    fs::write(&invalid_exe, b"invalid executable\n").unwrap();
    fs::set_permissions(&invalid_exe, fs::Permissions::from_mode(0o700)).unwrap();
    let descriptor = File::open("/dev/null").unwrap();
    let fd = descriptor.as_raw_fd();
    let capsule = os::seal(&true).unwrap();
    let capsule_fd = capsule.as_raw_fd();
    let capsule_identity = descriptor_identity(capsule_fd).unwrap();
    let candidate = pinned(&invalid_exe);
    let candidate_fd = candidate.file.as_raw_fd();
    let candidate_identity = descriptor_identity(candidate_fd).unwrap();
    let image = ExecImage {
        candidate,
        capsule,
        argv: vec![CString::new("invalid").unwrap()],
        environment: vec![],
        inherited: vec![fd],
        after_unshare: None,
    };
    assert!(image.execute().is_err());
    // SAFETY: fcntl merely observes these descriptor numbers in this thread.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    assert!(flags >= 0 && flags & libc::FD_CLOEXEC != 0);
    // Other tests can open a new file at either released descriptor number.
    // What must disappear is this owner's inode, not the reusable integer.
    assert_ne!(
        descriptor_identity(capsule_fd),
        Some(capsule_identity),
        "failed exec retained its capsule owner"
    );
    assert_ne!(
        descriptor_identity(candidate_fd),
        Some(candidate_identity),
        "failed exec retained its candidate owner"
    );
    drop(descriptor);
    fs::remove_dir_all(root).unwrap();
}

const FD_FIXTURE: &str = "runtime::restart::linux::tests::concurrent_probe_process";

fn descriptor_identity(fd: RawFd) -> Option<(u64, u64)> {
    let mut info = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: fstat initializes the full stat on success and never owns the fd.
    if unsafe { libc::fstat(fd, info.as_mut_ptr()) } != 0 {
        return None;
    }
    let info = unsafe { info.assume_init() };
    Some((info.st_dev, info.st_ino))
}

#[test]
#[ignore = "isolated probe checks forbidden handoff descriptors after exec"]
fn concurrent_probe_process() {
    let Ok(expected) = std::env::var("BILISTREAM_FORBIDDEN_FDS") else {
        return;
    };
    let expected: Vec<(RawFd, u64, u64)> = serde_json::from_str(&expected).unwrap();
    for (fd, device, inode) in expected {
        assert_ne!(
            descriptor_identity(fd),
            Some((device, inode)),
            "concurrent probe inherited private handoff fd{fd}"
        );
    }
}

#[test]
fn concurrent_probe_cannot_inherit_exec_thread_store_media_or_control() {
    let root = std::env::temp_dir().join(format!(
        "bilistream-exec-isolation-{}",
        os::monotonic_ns().unwrap()
    ));
    fs::create_dir_all(&root).unwrap();
    let store = crate::storage::Store::open(root.join("data"), root.join("key")).unwrap();
    let lock = store.export_restart_lock().unwrap();
    let (media, _media_peer) = std::os::unix::net::UnixStream::pair().unwrap();
    let (control, _control_peer) = std::os::unix::net::UnixStream::pair().unwrap();
    let candidate_path = root.join("invalid");
    fs::write(&candidate_path, b"invalid executable\n").unwrap();
    fs::set_permissions(&candidate_path, fs::Permissions::from_mode(0o700)).unwrap();
    let capsule = os::seal(&true).unwrap();
    let inherited = vec![
        lock.as_raw_fd(),
        media.as_raw_fd(),
        control.as_raw_fd(),
        capsule.as_raw_fd(),
    ];
    let forbidden: Vec<_> = inherited
        .iter()
        .map(|fd| {
            let (device, inode) = descriptor_identity(*fd).unwrap();
            (*fd, device, inode)
        })
        .collect();
    let (ready, ready_rx) = std::sync::mpsc::sync_channel(1);
    let (release, release_rx) = std::sync::mpsc::sync_channel(1);
    let image = ExecImage {
        candidate: pinned(&candidate_path),
        capsule,
        argv: vec![CString::new("invalid").unwrap()],
        environment: vec![],
        inherited,
        after_unshare: Some(Box::new(move || {
            ready.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        })),
    };
    let exec = std::thread::spawn(move || image.execute());
    ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let outcome = Command::new("/proc/self/exe")
        .args(["--exact", FD_FIXTURE, "--ignored", "--nocapture"])
        .env(
            "BILISTREAM_FORBIDDEN_FDS",
            serde_json::to_string(&forbidden).unwrap(),
        )
        .env_remove(CAPSULE_ENV)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .status();
    release.send(()).unwrap();
    assert!(exec.join().unwrap().is_err());
    assert!(outcome.unwrap().success());
    for fd in [lock.as_raw_fd(), media.as_raw_fd(), control.as_raw_fd()] {
        // SAFETY: these owners remain live in the original descriptor table.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        assert!(flags >= 0 && flags & libc::FD_CLOEXEC != 0);
    }
    drop(lock);
    drop(store);
    fs::remove_dir_all(root).unwrap();
}

const BUSY_FIXTURE: &str = "runtime::restart::linux::tests::busy_restart_process";

#[test]
#[ignore = "isolated subprocess for process-global restart admission"]
fn busy_restart_process() {
    if std::env::var_os("BILISTREAM_RESTART_BUSY_FIXTURE").is_none() {
        return;
    }
    crate::runtime::restart::early_entry().unwrap();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let supervisor = handoff::idle_restart_guard().await.unwrap();
            request_candidate_with(
                pinned(&std::env::current_exe().unwrap()),
                reserve_update_restart().unwrap(),
            )
            .await
            .unwrap();
            let deadline = Instant::now() + REQUEST_BUDGET + Duration::from_secs(1);
            while BUSY.load(Ordering::Acquire) {
                assert!(
                    Instant::now() < deadline,
                    "held supervisor prevented request expiry"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(crate::runtime::restart::status().state, "failed");
            // The deadline must release admission even though the same real lock
            // remains held. A cancelled update reservation also releases it.
            let admission = reserve_update_restart().unwrap();
            drop(admission);
            assert!(reserve_update_restart().is_ok());
            drop(supervisor);
        });
}

#[test]
fn pending_request_expires_while_supervisor_is_busy() {
    let directory = std::env::temp_dir().join(format!(
        "bilistream-restart-busy-{}",
        os::monotonic_ns().unwrap()
    ));
    fs::create_dir_all(&directory).unwrap();
    let executable = directory.join("bilistream");
    fs::copy("/proc/self/exe", &executable).unwrap();
    let mut child = ChildProcess(
        Command::new(&executable)
            .args(["--exact", BUSY_FIXTURE, "--ignored", "--nocapture"])
            .env("BILISTREAM_RESTART_BUSY_FIXTURE", "true")
            .env_remove(CAPSULE_ENV)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(Instant::now() < deadline, "busy fixture hung");
        std::thread::sleep(Duration::from_millis(20));
    }
    fs::remove_dir_all(directory).unwrap();
}

#[derive(Serialize, Deserialize)]
struct Report {
    main: os::ProcessIdentity,
    children: Vec<(u32, u64)>,
    session: u64,
    at_ns: u64,
    executable_inode: u64,
    push_time: Option<u32>,
    history: serde_json::Value,
    failures: (Vec<u64>, Vec<u64>),
}

fn history_rows(root: &Path) -> serde_json::Value {
    let connection = Connection::open(root.join("data/history.sqlite")).unwrap();
    connection.query_row(
        "SELECT s.id,s.eid,s.boot_id,s.started_at,s.ended_at,s.end_reason,r.id,r.eid,r.run,r.started_at,r.ended_at,
                (SELECT count(*) FROM sessions),(SELECT count(*) FROM runs)
         FROM sessions s JOIN runs r ON r.session_id=s.id ORDER BY s.id LIMIT 1",
        [],
        |row| Ok(serde_json::json!({
            "session_id":row.get::<_,i64>(0)?,"session_eid":row.get::<_,String>(1)?,
            "boot":row.get::<_,i64>(2)?,"session_start":row.get::<_,i64>(3)?,
            "session_end":row.get::<_,Option<i64>>(4)?,"reason":row.get::<_,Option<String>>(5)?,
            "run_id":row.get::<_,i64>(6)?,"run_eid":row.get::<_,String>(7)?,"run":row.get::<_,i64>(8)?,
            "run_start":row.get::<_,i64>(9)?,"run_end":row.get::<_,Option<i64>>(10)?,
            "sessions":row.get::<_,i64>(11)?,"runs":row.get::<_,i64>(12)?
        })),
    ).unwrap()
}

fn children() -> Vec<(u32, u64)> {
    let mut result = Vec::new();
    for entry in fs::read_dir("/proc").unwrap().filter_map(Result::ok) {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok())
        else {
            continue;
        };
        if let Ok(identity) = os::process_identity(pid) {
            if identity.parent == std::process::id()
                && fs::read_to_string(entry.path().join("comm"))
                    .is_ok_and(|comm| comm.trim() == "ffmpeg")
            {
                result.push((pid, identity.start_ticks));
            }
        }
    }
    result.sort_unstable();
    result
}

async fn report(root: &Path, name: &str, session: ffmpeg::FfmpegSession) {
    assert!(crate::history::flush(Duration::from_secs(3)).await);
    let value = Report {
        main: os::process_identity(std::process::id()).unwrap(),
        children: children(),
        session: session.id(),
        at_ns: os::monotonic_ns().unwrap(),
        executable_inode: fs::metadata(std::env::current_exe().unwrap())
            .unwrap()
            .ino(),
        push_time: rt::current_push_sample().push_time_secs,
        history: history_rows(root),
        failures: {
            let state = crate::cluster::cluster_state_read();
            (
                state.local_failed_restart_times.clone(),
                state.local_external_api_failure_times.clone(),
            )
        },
    };
    fs::write(root.join(name), serde_json::to_vec(&value).unwrap()).unwrap();
}

#[test]
#[ignore = "isolated subprocess entry for production restart continuity"]
fn restart_process() {
    let Some(root) = std::env::var_os(ROOT) else {
        return;
    };
    let root = PathBuf::from(root);
    let scenario = std::env::var("BILISTREAM_RESTART_FIXTURE_SCENARIO").unwrap_or_default();
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_writer(std::io::stderr)
        .try_init();
    let adopting = std::env::var_os(CAPSULE_ENV).is_some();
    assert!(crate::runtime::restart::early_entry().unwrap().is_none());
    if adopting && scenario.starts_with("startup-") {
        let deadline = PENDING
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .capsule
            .media
            .as_ref()
            .unwrap()
            .deadline_ns();
        fs::write(root.join("new-image.json"), serde_json::to_vec(&serde_json::json!({"deadline_ns":deadline,"entered_ns":os::monotonic_ns().unwrap()})).unwrap()).unwrap();
        if scenario == "startup-crash" {
            // Simulates failure before application ownership/Drop can run.
            std::process::exit(86);
        }
        assert_eq!(scenario, "startup-hang");
        while os::monotonic_ns().unwrap() <= deadline + 200_000_000 {
            std::thread::sleep(Duration::from_millis(10));
        }
        for (pid, _) in children() {
            assert!(
                !os::pidfd_alive(&os::open_pidfd(pid).unwrap()).unwrap(),
                "guardian failed to stop child at original deadline"
            );
            // SAFETY: these are direct fixture children; reap only their PID.
            unsafe {
                libc::waitpid(pid as i32, std::ptr::null_mut(), 0);
            }
        }
        fs::write(root.join("failed-image.json"), b"true").unwrap();
        return;
    }
    crate::install_crypto_provider();
    crate::AppState::new().install();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            if !adopting {
                let store = crate::storage::global().unwrap();
                store
                    .write(
                        "config.json",
                        serde_json::from_slice(&fs::read(root.join("config-seed.json")).unwrap())
                            .unwrap(),
                    )
                    .unwrap();
                std::os::unix::fs::symlink(store.data_dir(), root.join("data")).unwrap();
                fs::write(
                    root.join("store-root"),
                    store.data_dir().parent().unwrap().as_os_str().as_bytes(),
                )
                .unwrap();
            }
            crate::cluster::membership::Membership::new(crate::storage::global().unwrap())
                .initialize()
                .unwrap();
            let mut cfg = crate::config::load_config().await.unwrap();
            if adopting {
                ffmpeg::frame::tests::assert_helper_cleaned(&root);
                // Keep the new image idle long enough to measure data received while
                // only the independent guardian drains the original stderr pipes.
                tokio::time::sleep(Duration::from_millis(900)).await;
                crate::cluster::handoff::initialize().await.unwrap();
                adopt_before_services().await.unwrap();
                crate::cluster::handoff::reconcile_startup().await.unwrap();
                assert!(matches!(request().await, Err(error) if error.kind() == io::ErrorKind::WouldBlock));
                assert!(matches!(reserve_update_restart(), Err(error) if error.kind() == io::ErrorKind::WouldBlock));
                crate::events::seal();
                crate::cluster::start_execution_fence_watchdog();
                let resumed = take_pending().unwrap();
                let session = resumed.adopted.session();
                if scenario.starts_with("cluster-")
                    && !crate::cluster::restart::router_tests::exercise_pending(
                        &cfg, session, &root,
                    )
                    .await
                {
                    let guard = resumed.guard.unwrap();
                    guard.run_exited_at(
                        crate::storage::now(),
                        session.id(),
                        Some(0),
                        Some(true),
                        false,
                    );
                    guard.finish(crate::history::EndReason::ClusterHandoff);
                    assert!(crate::history::flush(Duration::from_secs(3)).await);
                    fs::write(
                        root.join("stopped.json"),
                        serde_json::to_vec(&history_rows(&root)).unwrap(),
                    )
                    .unwrap();
                    return;
                }
                relay::finish_adoption(resumed.adopted, &cfg).await.unwrap();
                report(&root, "after.json", session).await;
                tokio::time::sleep(Duration::from_secs(2)).await;
                report(&root, "progress.json", session).await;
                ffmpeg::stop_ffmpeg().await;
                let guard = resumed.guard.unwrap();
                guard.run_exited_at(
                    crate::storage::now(),
                    session.id(),
                    Some(0),
                    Some(true),
                    false,
                );
                guard.finish(crate::history::EndReason::UserStop);
                assert!(crate::history::flush(Duration::from_secs(3)).await);
                fs::write(
                    root.join("stopped.json"),
                    serde_json::to_vec(&history_rows(&root)).unwrap(),
                )
                .unwrap();
                return;
            }
            let fresh_peer = if scenario.starts_with("cluster-") {
                crate::cluster::restart::router_tests::prepare_cluster(&mut cfg, &root).await;
                if scenario == "cluster-resume-checkpoint" {
                    crate::cluster::handoff::initialize().await.unwrap();
                    crate::cluster::handoff::persist(&cfg).await.unwrap();
                }
                Some(crate::cluster::restart::router_tests::keep_peer_fresh(&cfg))
            } else { None };
            crate::history::start().await;
            crate::events::seal();
            crate::cluster::start_execution_fence_watchdog();
            let mode = std::env::var(MODE).unwrap();
            let output = std::env::var("BILISTREAM_RESTART_FIXTURE_OUTPUT").unwrap();
            let playlist = std::env::var("BILISTREAM_RESTART_FIXTURE_PLAYLIST").unwrap();
            let session = start_local_media(
                mode.contains("pipe"),
                mode.contains("cache"),
                output,
                playlist.clone(),
            )
            .await;
            let guard = crate::history::SessionGuard::start(
                &cfg,
                "YT",
                "restart-fixture",
                "restart fixture",
                None,
            );
            guard.run_started(session.id());
            handoff::current_run_history(session)
                .await
                .unwrap()
                .attach(guard.seq(), session.id());
            let selected = rt::StreamCandidate {
                requested_video_id: None,
                platform: rt::StreamPlatform::Youtube,
                is_live: true,
                topic: None,
                title: None,
                m3u8_url: Some(playlist.clone()),
                piped_ingest: None,
                stream_id: None,
                channel_name: "restart fixture".into(),
                channel_id: "restart-fixture".into(),
                area_v2: 0,
                is_priority: false,
            };
            let log = ffmpeg::FfmpegStreamIdentity::new(
                "local",
                "YT",
                "restart fixture",
                "restart-fixture",
            );
            let stream = crate::cluster::ClusterStreamIdentity {
                platform: "YT".into(),
                channel_name: selected.channel_name.clone(),
                channel_id: selected.channel_id.clone(),
                stream_id: None,
                title: None,
            };
            assert!(crate::cluster::local_may_push(&cfg, Some(stream.clone())));
            let source_client = None;
            let ctx = rt::PushLoop {
                cfg: &cfg,
                platform: "YT",
                channel_id: &selected.channel_id,
                channel_name: &selected.channel_name,
                cfg_title: "",
                history_area_v2: None,
                current_video_id: None,
                stream_log: &log,
                cluster_stream: &stream,
                selected_stream: &selected,
                source_client: &source_client,
                ffmpeg_source: rt::FfmpegSource::HlsUrl(playlist),
                ffmpeg_log_level: "error",
                lol_monitor: None,
            };
            let ready_by = Instant::now() + Duration::from_secs(15);
            while rt::current_push_sample().push_time_secs.is_none() {
                assert!(Instant::now() < ready_by, "real media never produced progress");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            // Include three cache segment cycles in the pre-exec cadence.
            tokio::time::sleep(Duration::from_secs(6)).await;
            for _ in 0..2 {
                crate::cluster::record_stream_exit(false);
                crate::cluster::record_external_api_result(false);
            }
            report(&root, "before.json", session).await;
            // Install a separate inode at the original path, exactly as a compatible
            // update does. The pinned replacement is what production exec must use.
            let installed = root.join("bilistream");
            let replacement = root.join("candidate");
            fs::copy(&installed, &replacement).unwrap();
            if scenario == "exec-error" {
                fs::write(&replacement, b"invalid installed executable\n").unwrap();
            }
            let candidate = pinned(&replacement);
            fs::rename(&installed, root.join("bilistream.old")).unwrap();
            fs::rename(&replacement, &installed).unwrap();
            if let Some(fresh_peer) = fresh_peer { fresh_peer.abort(); }
            assert!(crate::config::config_is_current(&cfg));
            if scenario == "config-changed" {
                let mut edited = cfg.clone();
                edited.interval += 1;
                crate::config::save_config(&mut edited).await.unwrap();
                assert!(!crate::config::config_is_current(&cfg));
                assert!(crate::config::config_is_current(&edited));
            }
            crate::cluster::restart::prepare(&cfg, session.id(), stream.clone()).unwrap();
            let reservation = reserve_update_restart().unwrap();
            assert!(matches!(reserve_update_restart(), Err(error) if error.kind() == io::ErrorKind::WouldBlock));
            drop(reservation);
            let _capture = if mode.contains("cache") {
                Some(ffmpeg::frame::tests::pending_capture(1, &root).await)
            } else { None };
            request_candidate_with(candidate, reserve_update_restart().unwrap()).await.unwrap();
            // The accepted request retains admission after the monitor takes it.
            assert!(matches!(admission(), Err(error) if error.kind() == io::ErrorKind::WouldBlock));
            let state = rt::PassState::default();
            let wait = relay::wait_for_push_exit(
                Some(session),
                &ctx,
                &state,
                Some(&guard),
                rt::PushMovingTime::default(),
            );
            if matches!(scenario.as_str(), "exec-error" | "config-changed") {
                let check = async {
                    let deadline = Instant::now() + Duration::from_secs(8);
                    while crate::runtime::restart::status().state != "failed" {
                        assert!(
                            Instant::now() < deadline,
                            "exec failure never returned to old runtime"
                        );
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    if scenario == "config-changed" {
                        let status = crate::runtime::restart::status();
                        assert_eq!(
                            status.reason.as_deref(),
                            Some("推流使用的配置已更新，不能接续原会话")
                        );
                        fs::write(
                            root.join("refused.json"),
                            serde_json::to_vec(&status).unwrap(),
                        )
                        .unwrap();
                        // The refusal is immediate; still observe real media
                        // over the same finite interval as a successful handoff.
                        tokio::time::sleep(Duration::from_millis(900)).await;
                    }
                    assert_eq!(ffmpeg::current_ffmpeg_session().await, Some(session));
                    report(&root, "after.json", session).await;
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    report(&root, "progress.json", session).await;
                    ffmpeg::stop_ffmpeg().await;
                };
                tokio::join!(wait, check);
                guard.run_exited_at(
                    crate::storage::now(),
                    session.id(),
                    Some(0),
                    Some(true),
                    false,
                );
                guard.finish(crate::history::EndReason::UserStop);
                assert!(crate::history::flush(Duration::from_secs(3)).await);
                fs::write(
                    root.join("stopped.json"),
                    serde_json::to_vec(&history_rows(&root)).unwrap(),
                )
                .unwrap();
                return;
            }
            let failure = async {
                loop {
                    assert_ne!(crate::runtime::restart::status().state, "failed", "restart preparation refused; see safe diagnostic above");
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            tokio::select! { _ = wait => {}, _ = failure => {} }
            panic!("coordinator returned instead of replacing the image");
        });
}

struct ChildProcess(std::process::Child);
impl Drop for ChildProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "requires ffmpeg/libx264; production coordinator performs four actual image replacements"]
fn coordinator_preserves_media_store_and_history_across_installed_update() {
    for (mode, scenario) in [
        ("direct", ""),
        ("direct-cache", ""),
        ("pipe", ""),
        ("pipe-cache", ""),
        ("pipe", "cluster-resume"),
        ("pipe", "cluster-resume-checkpoint"),
        ("pipe", "cluster-demote"),
        ("pipe", "cluster-prepare"),
        ("pipe", "cluster-owner-change"),
    ] {
        if std::env::var("BILISTREAM_RESTART_FIXTURE_ONLY")
            .is_ok_and(|only| only != scenario && only != mode)
        {
            continue;
        }
        assert_scenario(mode, scenario);
    }
}

#[test]
#[ignore = "requires ffmpeg/libx264; checks real exec rollback and failed new-image bounds"]
fn coordinator_recovers_exec_error_and_bounds_failed_new_images() {
    for scenario in ["exec-error", "startup-hang", "startup-crash"] {
        if std::env::var("BILISTREAM_RESTART_FIXTURE_ONLY").is_ok_and(|only| only != scenario) {
            continue;
        }
        assert_scenario("pipe", scenario);
    }
}

#[test]
#[ignore = "requires ffmpeg/libx264; verifies a stale config refuses restart while media continues"]
fn coordinator_refuses_changed_config_without_disturbing_media() {
    assert_scenario("pipe", "config-changed");
}

fn assert_scenario(mode: &str, scenario: &str) {
    let root = std::env::temp_dir().join(format!(
        "bilistream-coordinator-{mode}-{scenario}-{}",
        os::monotonic_ns().unwrap()
    ));
    fs::create_dir_all(&root).unwrap();
    let mut cfg = crate::test_support::config("local", 0);
    cfg.cluster.enabled = false;
    cfg.history.enabled = true;
    cfg.history.bili_stop_summary = false;
    cfg.bililive.room = 0;
    cfg.bililive.enable_danmaku_command = false;
    cfg.enable_lol_monitor = false;
    fs::write(
        root.join("config-seed.json"),
        serde_json::to_vec(&cfg).unwrap(),
    )
    .unwrap();
    let installed = root.join("bilistream");
    fs::copy("/proc/self/exe", &installed).unwrap();
    let media = LocalMedia::new(root.join("source"), !mode.starts_with("pipe"));
    let (output, samples, receiver) = local_receiver();
    let mut child = ChildProcess(
        Command::new(&installed)
            .args(["--exact", FIXTURE, "--ignored", "--nocapture"])
            .env(ROOT, &root)
            .env(MODE, mode)
            .env("BILISTREAM_RESTART_FIXTURE_SCENARIO", scenario)
            .env("BILISTREAM_RESTART_FIXTURE_OUTPUT", output)
            .env("BILISTREAM_RESTART_FIXTURE_PLAYLIST", &media.playlist)
            .env("BILISTREAM_DATA_DIR", root.join("data"))
            .env("BILISTREAM_KEY_FILE", root.join("key"))
            .current_dir(&root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(45);
    let mut competing = None;
    let mut checked = 0;
    loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            assert!(
                if scenario == "startup-crash" {
                    status.code() == Some(86)
                } else {
                    status.success()
                },
                "{mode}/{scenario}: fixture failed"
            );
            break;
        }
        assert!(Instant::now() < deadline, "{mode}: fixture timed out");
        if root.join("before.json").exists()
            && !root.join("stopped.json").exists()
            && !scenario.starts_with("startup-")
        {
            let file = competing.get_or_insert_with(|| {
                File::options()
                    .read(true)
                    .write(true)
                    .open(root.join("data/instance.lock"))
                    .unwrap()
            });
            assert!(
                file.try_lock().is_err(),
                "{mode}: installation lock opened during exec"
            );
            checked += 1;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(scenario.starts_with("startup-") || checked > 10);
    receiver.join().unwrap();
    save_fixture_reports(&root, mode, scenario, &samples.lock().unwrap());
    let read_report =
        |name| serde_json::from_slice::<Report>(&fs::read(root.join(name)).unwrap()).unwrap();
    let before = read_report("before.json");
    if scenario.starts_with("startup-") {
        let image: serde_json::Value =
            serde_json::from_slice(&fs::read(root.join("new-image.json")).unwrap()).unwrap();
        let deadline = image["deadline_ns"].as_u64().unwrap();
        assert!(deadline > image["entered_ns"].as_u64().unwrap());
        for (pid, _) in &before.children {
            if let Ok(fd) = os::open_pidfd(*pid) {
                assert!(
                    !os::pidfd_alive(&fd).unwrap(),
                    "{scenario}: original media survived"
                );
            }
        }
        let samples = samples.lock().unwrap();
        let last = samples.reads.last().unwrap().0;
        assert!(
            last < deadline + 200_000_000,
            "{scenario}: data continued past original deadline"
        );
        if scenario == "startup-hang" {
            assert!(root.join("failed-image.json").exists());
        }
        println!("coordinator {scenario}: original children stopped, last receiver data {}ms before original deadline", deadline.saturating_sub(last)/1_000_000);
        drop(samples);
        drop(media);
        cleanup(&root);
        return;
    }
    if scenario.starts_with("cluster-")
        && !matches!(scenario, "cluster-resume" | "cluster-resume-checkpoint")
    {
        assert!(root.join("stopped.json").exists());
        for (pid, _) in &before.children {
            assert!(
                os::process_identity(*pid).is_err(),
                "{scenario}: child survived signed stop"
            );
        }
        println!("coordinator {scenario}: original media children stopped by signed control");
        drop(media);
        cleanup(&root);
        return;
    }
    let after = read_report("after.json");
    let progress = read_report("progress.json");
    assert_eq!(before.main.pid, after.main.pid);
    assert_eq!(before.main.start_ticks, after.main.start_ticks);
    assert_eq!(before.main.parent, after.main.parent);
    assert_eq!(before.main.group, after.main.group);
    assert_eq!(
        before.children, after.children,
        "{mode}: original media children changed"
    );
    assert_eq!(before.session, after.session);
    assert_eq!(
        before.failures, after.failures,
        "{mode}: restart erased or refreshed failure windows"
    );
    if matches!(scenario, "exec-error" | "config-changed") {
        assert_eq!(before.executable_inode, after.executable_inode);
        assert_eq!(before.history["boot"], after.history["boot"]);
    } else {
        assert_ne!(
            before.executable_inode, after.executable_inode,
            "{mode}: installed update was not exec'd"
        );
        assert_ne!(before.history["boot"], after.history["boot"]);
    }
    assert!(
        progress.push_time > after.push_time,
        "{mode}: real push progress did not advance"
    );
    for key in [
        "session_id",
        "session_eid",
        "session_start",
        "run_id",
        "run_eid",
        "run",
        "run_start",
        "sessions",
        "runs",
    ] {
        assert_eq!(
            before.history[key], after.history[key],
            "{mode}: history {key} changed"
        );
    }
    assert!(after.history["session_end"].is_null());
    assert!(after.history["run_end"].is_null());
    let stopped: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("stopped.json")).unwrap()).unwrap();
    assert_eq!(stopped["reason"], "user_stop");
    assert!(!stopped["run_end"].is_null());
    for (pid, _) in &after.children {
        assert!(
            os::process_identity(*pid).is_err(),
            "{mode}: child survived stop"
        );
    }
    let record = samples.lock().unwrap();
    assert_eq!(record.connections, 1, "{mode}: output reconnected");
    let during = record
        .reads
        .iter()
        .filter(|(at, _)| *at >= before.at_ns && *at <= after.at_ns)
        .count();
    assert!(during >= 5, "{mode}: receiver got no media across exec");
    let baseline = record
        .reads
        .windows(2)
        .filter(|pair| pair[1].0 < before.at_ns)
        .map(|pair| pair[1].0 - pair[0].0)
        .max()
        .unwrap();
    let gap = record
        .reads
        .windows(2)
        .filter(|pair| pair[1].0 >= before.at_ns && pair[0].0 <= after.at_ns)
        .map(|pair| pair[1].0 - pair[0].0)
        .max()
        .unwrap();
    let evidence = std::env::temp_dir().join(format!(
        "bilistream-coordinator-receiver-{mode}-{scenario}-{}.json",
        before.at_ns
    ));
    fs::write(&evidence, serde_json::to_vec(&serde_json::json!({"reads":record.reads,"connections":record.connections,"before":before.at_ns,"after":after.at_ns,"baseline_gap_ns":baseline,"exec_gap_ns":gap})).unwrap()).unwrap();
    assert!(
        gap <= baseline + 250_000_000 && gap <= 1_000_000_000,
        "{mode}: baseline{}ms execgap{}ms",
        baseline / 1_000_000,
        gap / 1_000_000
    );
    println!("coordinator {mode}/{scenario}: {} children retained, {during} receiver samples across exec, baseline{}ms/max gap{}ms, same SQL session/run; {}", after.children.len(), baseline/1_000_000,gap/1_000_000,evidence.display());
    drop(record);
    drop(media);
    cleanup(&root);
}

fn cleanup(root: &Path) {
    let store_root = PathBuf::from(std::ffi::OsString::from_vec(
        fs::read(root.join("store-root")).unwrap(),
    ));
    fs::remove_dir_all(store_root).unwrap();
    fs::remove_dir_all(root).unwrap();
}

fn save_fixture_reports(
    root: &Path,
    mode: &str,
    scenario: &str,
    receiver: &crate::plugins::ffmpeg::handoff::tests::ReceiverSamples,
) {
    let Some(destination) = std::env::var_os("BILISTREAM_RESTART_FIXTURE_ARTIFACT_DIR") else {
        return;
    };
    let directory = PathBuf::from(destination).join(format!("{mode}-{scenario}"));
    fs::create_dir_all(&directory).unwrap();
    for name in [
        "before.json",
        "after.json",
        "progress.json",
        "stopped.json",
        "new-image.json",
        "failed-image.json",
        "refused.json",
    ] {
        if root.join(name).exists() {
            fs::copy(root.join(name), directory.join(name)).unwrap();
        }
    }
    fs::write(
        directory.join("receiver-samples.json"),
        serde_json::to_vec(
            &serde_json::json!({"connections":receiver.connections,"reads":receiver.reads}),
        )
        .unwrap(),
    )
    .unwrap();
}
