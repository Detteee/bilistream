//! The subprocess boundary: how bilistream runs external tools.
//!
//! Every external command (yt-dlp, ffmpeg, streamlink, renice) goes through here
//! so that three properties hold in one place: a deadline, a bounded output
//! buffer, and a supervisor that reaps the child even when the caller's future
//! is dropped. Windows hides the console window from the same module.
//!
//! Cancellation is a signal, not dropping the supervisor: a caller that owns
//! temporary files must await the result before removing them.

use std::future::Future;
use std::io;
use std::process::{Command, Output, Stdio};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::{mpsc, Semaphore};

const MAX_OUTPUT_BYTES: u64 = 8 * 1024 * 1024;
static PROCESS_SLOTS: Semaphore = Semaphore::const_new(4);
const PROGRESS_MARKER: &[u8] = b"BILISTREAM_PROGRESS ";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ProcessProgress {
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
}

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(target_os = "windows")]
const DETACHED_PROCESS: u32 = 0x0000_0008;

pub fn executable_command(windows_name: &str, default_name: &str) -> String {
    if cfg!(target_os = "windows") {
        if let Ok(exe_path) = std::env::current_exe() {
            if let Some(exe_dir) = exe_path.parent() {
                let local_exe = exe_dir.join(windows_name);
                if local_exe.exists() {
                    return local_exe.to_string_lossy().to_string();
                }
            }
        }
        windows_name.to_string()
    } else {
        default_name.to_string()
    }
}

#[cfg(target_os = "windows")]
pub fn configure_no_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
}

#[cfg(not(target_os = "windows"))]
pub fn configure_no_window(_cmd: &mut Command) {}

#[cfg(target_os = "windows")]
pub fn configure_tokio_no_window(cmd: &mut tokio::process::Command) {
    cmd.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
}

#[cfg(not(target_os = "windows"))]
pub fn configure_tokio_no_window(_cmd: &mut tokio::process::Command) {}

async fn read_limited(reader: impl AsyncRead + Unpin) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .take(MAX_OUTPUT_BYTES + 1)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() as u64 > MAX_OUTPUT_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "subprocess output limit exceeded",
        ));
    }
    Ok(bytes)
}

fn progress_from_line(line: &[u8]) -> Option<ProcessProgress> {
    let marker = line
        .windows(PROGRESS_MARKER.len())
        .position(|window| window == PROGRESS_MARKER)?;
    let values = std::str::from_utf8(&line[marker + PROGRESS_MARKER.len()..]).ok()?;
    let mut fields = values.split_ascii_whitespace();
    let downloaded_bytes = fields.next()?.parse().ok()?;
    let total_bytes = fields
        .next()
        .and_then(|value| value.parse().ok())
        .or_else(|| fields.next().and_then(|value| value.parse().ok()));
    Some(ProcessProgress {
        downloaded_bytes,
        total_bytes,
    })
}

async fn read_limited_with_progress(
    mut reader: impl AsyncRead + Unpin,
    progress: mpsc::Sender<ProcessProgress>,
) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut chunk = [0; 8192];
    let mut line = Vec::with_capacity(256);
    let mut oversized_line = false;
    loop {
        let read = reader.read(&mut chunk).await?;
        if read == 0 {
            if !oversized_line {
                if let Some(update) = progress_from_line(&line) {
                    let _ = progress.try_send(update);
                }
            }
            break;
        }
        if bytes.len().saturating_add(read) as u64 > MAX_OUTPUT_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "subprocess output limit exceeded",
            ));
        }
        for byte in &chunk[..read] {
            if *byte == b'\n' {
                if !oversized_line {
                    if let Some(update) = progress_from_line(&line) {
                        let _ = progress.try_send(update);
                    }
                }
                line.clear();
                oversized_line = false;
            } else if !oversized_line {
                if line.len() < 4096 {
                    line.push(*byte);
                } else {
                    line.clear();
                    oversized_line = true;
                }
            }
        }
        bytes.extend_from_slice(&chunk[..read]);
    }
    Ok(bytes)
}

/// Drain both pipes concurrently with exit, including queueing in the deadline.
/// A detached supervisor reaps the child even if the caller drops its future.
pub async fn command_output_with_timeout(
    command: Command,
    limit: Duration,
    label: &str,
) -> io::Result<Output> {
    let deadline = tokio::time::Instant::now() + limit;
    let label = label.to_owned();
    let (mut sender, receiver) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let result =
            command_output_cancellable(command, deadline, &label, sender.closed(), None).await;
        let _ = sender.send(result);
    });
    receiver
        .await
        .map_err(|_| io::Error::other("subprocess supervisor stopped"))?
}

/// Run a command while forwarding bounded, parsed transfer updates from its
/// stderr. The channel uses `try_send`, so a slow observer never blocks pipe
/// draining or lets progress output fill the subprocess buffer.
pub(crate) async fn command_output_with_timeout_and_progress(
    command: Command,
    limit: Duration,
    label: &str,
    progress: mpsc::Sender<ProcessProgress>,
) -> io::Result<Output> {
    let deadline = tokio::time::Instant::now() + limit;
    let label = label.to_owned();
    let (mut sender, receiver) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let result = command_output_cancellable_inner(
            command,
            deadline,
            &label,
            sender.closed(),
            None,
            Some(progress),
        )
        .await;
        let _ = sender.send(result);
    });
    receiver
        .await
        .map_err(|_| io::Error::other("subprocess supervisor stopped"))?
}

/// Caller owns temporary resources and must await this before removing them.
/// Cancellation is a signal, not dropping the owning supervisor future.
pub(crate) async fn command_output_cancellable(
    command: Command,
    deadline: tokio::time::Instant,
    label: &str,
    cancelled: impl Future<Output = ()>,
    pid_file: Option<&std::path::Path>,
) -> io::Result<Output> {
    command_output_cancellable_inner(command, deadline, label, cancelled, pid_file, None).await
}

pub(crate) async fn command_output_cancellable_with_progress(
    command: Command,
    deadline: tokio::time::Instant,
    label: &str,
    cancelled: impl Future<Output = ()>,
    pid_file: Option<&std::path::Path>,
    progress: mpsc::Sender<ProcessProgress>,
) -> io::Result<Output> {
    command_output_cancellable_inner(
        command,
        deadline,
        label,
        cancelled,
        pid_file,
        Some(progress),
    )
    .await
}

async fn command_output_cancellable_inner(
    command: Command,
    deadline: tokio::time::Instant,
    label: &str,
    cancelled: impl Future<Output = ()>,
    pid_file: Option<&std::path::Path>,
    progress: Option<mpsc::Sender<ProcessProgress>>,
) -> io::Result<Output> {
    let timed_out = || io::Error::new(io::ErrorKind::TimedOut, format!("{label} timed out"));
    let interrupted = || io::Error::new(io::ErrorKind::Interrupted, "subprocess cancelled");
    tokio::pin!(cancelled);
    let _permit = tokio::select! {
        biased;
        _ = &mut cancelled => return Err(interrupted()),
        result = tokio::time::timeout_at(deadline, PROCESS_SLOTS.acquire()) => {
            result.map_err(|_| timed_out())?.map_err(io::Error::other)?
        }
    };
    let mut command = tokio::process::Command::from(command);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command.spawn()?;
    // wait() may reap the root before a descendant closes its inherited pipe.
    // Keep the process-group identity for timeout/output-limit cleanup.
    let pid = child.id();
    if let (Some(path), Some(pid)) = (pid_file, pid) {
        if let Err(error) = crate::storage::paths::write_private(path, pid.to_string().as_bytes()) {
            kill_and_reap(&mut child, Some(pid)).await;
            return Err(error);
        }
    }
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("stdout pipe missing"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("stderr pipe missing"))?;
    let result = tokio::select! {
        biased;
        _ = &mut cancelled => Err(interrupted()),
        result = tokio::time::timeout_at(deadline, async {
        let stdout_progress = progress.clone();
        let stderr_progress = progress;
        let stdout = async move {
            if let Some(progress) = stdout_progress {
                read_limited_with_progress(stdout, progress).await
            } else {
                read_limited(stdout).await
            }
        };
        let stderr = async move {
            if let Some(progress) = stderr_progress {
                read_limited_with_progress(stderr, progress).await
            } else {
                read_limited(stderr).await
            }
        };
        let (status, stdout, stderr) = tokio::try_join!(child.wait(), stdout, stderr)?;
        Ok::<_, io::Error>(Output {
            status,
            stdout,
            stderr,
        })
        }) => result.unwrap_or_else(|_| Err(timed_out())),
    };
    let error = match result {
        Ok(output) => return Ok(output),
        Err(error) => error,
    };
    // The supervisor owns this child until reap, including caller cancellation.
    kill_and_reap(&mut child, pid).await;
    Err(error)
}

async fn kill_and_reap(child: &mut tokio::process::Child, pid: Option<u32>) {
    if let Some(pid) = pid {
        #[cfg(unix)]
        // Each one-shot child was spawned as its own process-group leader.
        unsafe {
            libc::kill(-(pid as i32), libc::SIGKILL);
        }
        #[cfg(windows)]
        {
            // Match the ingest supervisor's tree cleanup, before killing the
            // root so taskkill can still discover installer descendants. If
            // the root has already exited Windows cannot reconstruct its tree.
            let mut command = tokio::process::Command::new("taskkill");
            configure_tokio_no_window(&mut command);
            command
                .args(["/F", "/T", "/PID", &pid.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            if let Ok(mut terminator) = command.spawn() {
                if tokio::time::timeout(Duration::from_secs(5), terminator.wait())
                    .await
                    .is_err()
                {
                    let _ = terminator.kill().await;
                    let _ = terminator.wait().await;
                }
            }
        }
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
}

#[cfg(test)]
mod process_tests {
    use super::*;

    #[test]
    fn parses_only_explicit_download_progress_and_uses_estimated_size_when_needed() {
        assert_eq!(
            progress_from_line(b"[download] BILISTREAM_PROGRESS 1048576 NA 4194304\r"),
            Some(ProcessProgress {
                downloaded_bytes: 1_048_576,
                total_bytes: Some(4_194_304),
            })
        );
        assert_eq!(
            progress_from_line(b"BILISTREAM_PROGRESS 42 100 120\n"),
            Some(ProcessProgress {
                downloaded_bytes: 42,
                total_bytes: Some(100),
            })
        );
        assert_eq!(progress_from_line(b"[download] token=do-not-parse\n"), None);
        assert_eq!(
            progress_from_line(b"BILISTREAM_PROGRESS unknown NA NA"),
            None
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn progress_is_forwarded_while_stdout_and_stderr_are_drained() {
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "printf 'BILISTREAM_PROGRESS 12 24 30\\n' >&2; printf ok",
        ]);
        let (progress_tx, mut progress_rx) = mpsc::channel(1);
        let output = command_output_with_timeout_and_progress(
            command,
            Duration::from_secs(5),
            "progress fixture",
            progress_tx,
        )
        .await
        .unwrap();

        assert!(output.status.success());
        assert_eq!(output.stdout, b"ok");
        assert_eq!(
            progress_rx.recv().await,
            Some(ProcessProgress {
                downloaded_bytes: 12,
                total_bytes: Some(24),
            })
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn progress_template_written_to_stdout_is_forwarded_too() {
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "printf 'BILISTREAM_PROGRESS 24 48 60\\n'; printf ok >&2",
        ]);
        let (progress_tx, mut progress_rx) = mpsc::channel(1);
        let output = command_output_with_timeout_and_progress(
            command,
            Duration::from_secs(5),
            "stdout progress fixture",
            progress_tx,
        )
        .await
        .unwrap();

        assert!(output.status.success());
        assert_eq!(output.stderr, b"ok");
        assert_eq!(
            progress_rx.recv().await,
            Some(ProcessProgress {
                downloaded_bytes: 24,
                total_bytes: Some(48),
            })
        );
    }

    #[cfg(unix)]
    struct Marker(std::path::PathBuf);
    #[cfg(unix)]
    impl Marker {
        fn new() -> Self {
            let mut nonce = [0; 8];
            getrandom::fill(&mut nonce).unwrap();
            Self(std::env::temp_dir().join(format!(
                "bilistream-process-{:x}.pid",
                u64::from_le_bytes(nonce)
            )))
        }
        async fn pid(&self) -> i32 {
            tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    if let Ok(pid) = std::fs::read_to_string(&self.0) {
                        if let Ok(pid) = pid.parse() {
                            break pid;
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap()
        }
    }
    #[cfg(unix)]
    impl Drop for Marker {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn fixture(mode: &str) -> Command {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args([
            "--exact",
            "plugins::subprocess::process_tests::subprocess_fixture",
            "--ignored",
            "--nocapture",
        ]);
        command.env("BILISTREAM_PROCESS_TEST", mode);
        command
    }

    // Run in a child test process, so tests do not depend on Python or a shell.
    #[test]
    #[ignore = "subprocess fixture"]
    fn subprocess_fixture() {
        use std::io::Write;
        match std::env::var("BILISTREAM_PROCESS_TEST").as_deref() {
            Ok("verbose") => {
                std::io::stdout()
                    .write_all(&vec![b'x'; 1024 * 1024])
                    .unwrap();
                std::io::stderr()
                    .write_all(&vec![b'y'; 1024 * 1024])
                    .unwrap();
            }
            Ok("oversize") => {
                let block = [b'x'; 8192];
                for _ in 0..=MAX_OUTPUT_BYTES / block.len() as u64 {
                    if std::io::stdout().write_all(&block).is_err() {
                        break;
                    }
                }
            }
            Ok("sleep") => {
                if let Ok(path) = std::env::var("BILISTREAM_PROCESS_PID") {
                    std::fs::write(path, std::process::id().to_string()).unwrap();
                }
                std::thread::sleep(Duration::from_secs(30));
            }
            Ok("orphan-pipe") => {
                // The descendant inherits stdout/stderr and the supervisor's
                // process group. Its direct parent exits before the deadline.
                // Waiting here would remove the exact parent-exit condition
                // this isolated fixture is meant to exercise.
                #[allow(clippy::zombie_processes)]
                let _child = fixture("sleep").spawn().unwrap();
            }
            Ok("image") => {
                std::io::stdout()
                    .write_all(b"\xff\xd8synthetic-frame\xff\xd9")
                    .unwrap();
            }
            _ => {}
        }
    }

    #[tokio::test]
    async fn drains_both_pipes_larger_than_os_buffers() {
        let output =
            command_output_with_timeout(fixture("verbose"), Duration::from_secs(10), "fixture")
                .await
                .unwrap();
        assert!(output.status.success());
        assert!(output.stdout.iter().filter(|&&b| b == b'x').count() >= 1024 * 1024);
        assert_eq!(output.stderr, vec![b'y'; 1024 * 1024]);
    }

    #[tokio::test]
    async fn rejects_excessive_output() {
        let error =
            command_output_with_timeout(fixture("oversize"), Duration::from_secs(10), "fixture")
                .await
                .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[tokio::test]
    async fn enforces_deadline_without_blocking_runtime() {
        let started = tokio::time::Instant::now();
        let error =
            command_output_with_timeout(fixture("sleep"), Duration::from_millis(100), "fixture")
                .await
                .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancelled_waiter_reaps_its_child() {
        let marker = Marker::new();
        let mut command = fixture("sleep");
        command.env("BILISTREAM_PROCESS_PID", &marker.0);
        let task = tokio::spawn(command_output_with_timeout(
            command,
            Duration::from_secs(10),
            "cancel fixture",
        ));
        let pid = marker.pid().await;
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        tokio::time::timeout(Duration::from_secs(3), async {
            while unsafe { libc::kill(pid, 0) } == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn timeout_kills_pipe_holding_descendant_after_parent_exits() {
        let marker = Marker::new();
        let mut command = fixture("orphan-pipe");
        command.env("BILISTREAM_PROCESS_PID", &marker.0);
        let task = tokio::spawn(command_output_with_timeout(
            command,
            Duration::from_secs(1),
            "orphan fixture",
        ));
        let pid = marker.pid().await;
        let error = task.await.unwrap().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
                    Err(error) if error.kind() == io::ErrorKind::NotFound => break,
                    Ok(stat)
                        if stat
                            .rsplit_once(')')
                            .is_some_and(|(_, tail)| tail.starts_with(" Z ")) =>
                    {
                        break
                    }
                    _ => tokio::time::sleep(Duration::from_millis(5)).await,
                }
            }
        })
        .await
        .expect("descendant remained live after the parent had already exited");
    }
}
