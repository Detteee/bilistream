use super::*;
use std::os::fd::AsRawFd;
use std::process::Stdio;

#[test]
#[ignore = "subprocess entry for production guardian protocol tests"]
fn guardian_fixture() {
    let Ok(fd) = std::env::var("BILISTREAM_GUARDIAN_TEST_FD") else {
        return;
    };
    if std::env::var_os("BILISTREAM_GUARDIAN_TEST_PREARM_FAILURE").is_some() {
        return;
    }
    // Errors are expected when deadline/failure tests deliberately exercise a
    // guarded stop. This fixture never constructs the backend or a Store.
    let _ = run(fd.parse().unwrap());
}

fn publisher(flood: bool) -> std::process::Child {
    let script = if flood {
        "while :; do printf 'diagnostic diagnostic diagnostic diagnostic\\n' >&2; done"
    } else {
        "sleep 300"
    };
    Command::new("sh")
        .arg("-c")
        .arg(script)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

#[tokio::test]
async fn guardian_deadline_survives_unbounded_diagnostic_output() {
    let mut child = publisher(true);
    let pipe = child.stderr.take().unwrap();
    let identity = linux::process_identity(child.id()).unwrap();
    let deadline = linux::monotonic_ns().unwrap() + 800_000_000;
    let mut guard = Guardian::spawn(deadline, &[(identity, false)], &[pipe.as_raw_fd()]).unwrap();
    guard.await_armed().await.unwrap();
    let limit = std::time::Instant::now() + Duration::from_secs(3);
    loop {
        if child.try_wait().unwrap().is_some() {
            break;
        }
        assert!(
            std::time::Instant::now() < limit,
            "stderr flood prevented guardian deadline"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    guard.finish_stopped().await;
}

#[tokio::test]
async fn guardian_reader_handoff_and_disarm_leave_original_child_alive() {
    let mut child = publisher(false);
    let pipe = child.stderr.take().unwrap();
    let identity = linux::process_identity(child.id()).unwrap();
    let deadline = linux::monotonic_ns().unwrap() + 2_000_000_000;
    let mut guard = Guardian::spawn(deadline, &[(identity, false)], &[pipe.as_raw_fd()]).unwrap();
    guard.await_armed().await.unwrap();
    guard.pause_readers().await.unwrap();
    guard.disarm().await.unwrap();
    assert!(child.try_wait().unwrap().is_none());
    child.kill().unwrap();
    child.wait().unwrap();
}

#[tokio::test]
async fn dropped_control_endpoint_fences_without_waiting_for_deadline() {
    let mut child = publisher(false);
    let pipe = child.stderr.take().unwrap();
    let identity = linux::process_identity(child.id()).unwrap();
    let deadline = linux::monotonic_ns().unwrap() + 20_000_000_000;
    let mut guard = Guardian::spawn(deadline, &[(identity, false)], &[pipe.as_raw_fd()]).unwrap();
    guard.await_armed().await.unwrap();
    let guardian_pid = guard.ticket.pid;
    drop(guard);
    let limit = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        if child.try_wait().unwrap().is_some() {
            break;
        }
        assert!(
            std::time::Instant::now() < limit,
            "guardian retained an extra control endpoint"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let mut status = 0;
    // SAFETY: test owns the verified guard child; its only endpoint closed above.
    unsafe {
        libc::waitpid(guardian_pid as i32, &mut status, 0);
    }
}

#[tokio::test]
#[ignore = "subprocess entry for parent-death process-group regression"]
async fn parent_fixture() {
    let Ok(path) = std::env::var("BILISTREAM_GUARDIAN_PARENT_FILE") else {
        return;
    };
    use std::io::BufRead;
    let exit_leader = std::env::var_os("BILISTREAM_GUARDIAN_EXIT_LEADER").is_some();
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(if exit_leader {
            "sleep 300 & echo $!; read exit; exit 0"
        } else {
            "sleep 300 & echo $!; wait"
        })
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut muxer = String::new();
    std::io::BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut muxer)
        .unwrap();
    let pipe = child.stderr.take().unwrap();
    let identity = linux::process_identity(child.id()).unwrap();
    let mut push = Command::new("sleep")
        .arg("300")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let push_pipe = push.stderr.take().unwrap();
    let push_identity = linux::process_identity(push.id()).unwrap();
    let deadline = linux::monotonic_ns().unwrap() + 20_000_000_000;
    let mut guard = Guardian::spawn(
        deadline,
        &[(identity, true), (push_identity, false)],
        &[pipe.as_raw_fd(), push_pipe.as_raw_fd()],
    )
    .unwrap();
    guard.await_armed().await.unwrap();
    let _push_waiter = tokio::task::spawn_blocking(move || push.wait());
    if exit_leader {
        child.stdin.take().unwrap().write_all(b"exit\n").unwrap();
        assert!(child.wait().unwrap().success());
        assert!(linux::process_identity(identity.pid).is_err());
        // Deterministically enter the same state produced when init reaps an
        // exited ingest leader after main death: only its descendants remain.
        std::fs::write(
            &path,
            format!("{} {} {}", identity.pid, muxer.trim(), push_identity.pid),
        )
        .unwrap();
        std::future::pending::<()>().await;
    }
    std::fs::write(
        path,
        format!("{} {} {}", child.id(), muxer.trim(), push_identity.pid),
    )
    .unwrap();
    let status = tokio::task::spawn_blocking(move || child.wait())
        .await
        .unwrap()
        .unwrap();
    panic!("source exited before the fixture parent was killed: {status}");
}

#[test]
fn parent_death_fences_ingest_descendants_after_reparenting() {
    parent_death_fence_case(false);
}

#[test]
fn parent_death_fences_descendants_after_ingest_leader_is_reaped() {
    parent_death_fence_case(true);
}

fn parent_death_fence_case(exit_leader: bool) {
    let path = std::env::temp_dir().join(format!(
        "bilistream-guardian-parent-{}-{}",
        std::process::id(),
        linux::monotonic_ns().unwrap()
    ));
    let mut command = Command::new("/proc/self/exe");
    command
        .args([
            "--exact",
            "plugins::ffmpeg::handoff::guardian::tests::parent_fixture",
            "--ignored",
            "--nocapture",
        ])
        .env("BILISTREAM_GUARDIAN_PARENT_FILE", &path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if exit_leader {
        command.env("BILISTREAM_GUARDIAN_EXIT_LEADER", "true");
    }
    let mut parent = command.spawn().unwrap();
    let limit = std::time::Instant::now() + Duration::from_secs(5);
    let pids = loop {
        if let Ok(text) = std::fs::read_to_string(&path) {
            break text
                .split_whitespace()
                .map(|value| value.parse::<u32>().unwrap())
                .collect::<Vec<_>>();
        }
        assert!(
            std::time::Instant::now() < limit,
            "parent fixture did not arm"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    let cleanup = pids
        .iter()
        .enumerate()
        .skip(usize::from(exit_leader))
        .map(|(index, pid)| {
            let fd = linux::open_pidfd(*pid).unwrap();
            let identity = linux::process_identity(*pid).unwrap();
            if index < 2 {
                assert_eq!(identity.group, pids[0]);
            } else {
                assert_eq!(identity.parent, parent.id());
                assert_ne!(identity.group, pids[0]);
            }
            fd
        })
        .collect::<Vec<_>>();
    let mut unrelated = Command::new("sleep").arg("300").spawn().unwrap();
    parent.kill().unwrap();
    parent.wait().unwrap();
    let limit = std::time::Instant::now() + Duration::from_secs(2);
    let stopped = loop {
        let all_stopped = pids.iter().all(|pid| {
            std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .map(|stat| stat.rsplit_once(')').unwrap().1.split_whitespace().next() == Some("Z"))
                .unwrap_or(true)
        });
        if all_stopped {
            break true;
        }
        if std::time::Instant::now() >= limit {
            break false;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    // Cleanup precedes assertions so a failed regression never leaves sleepers.
    let unrelated_survived = unrelated.try_wait().unwrap().is_none();
    unrelated.kill().unwrap();
    unrelated.wait().unwrap();
    for pidfd in cleanup {
        let _ = linux::signal_pidfd(&pidfd, libc::SIGKILL);
    }
    let _ = std::fs::remove_file(path);
    assert!(stopped, "parent death left an ingest descendant alive");
    assert!(unrelated_survived, "guardian killed an unrelated child");
}
