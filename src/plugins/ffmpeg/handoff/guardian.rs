//! A restart-only safety process. It drains opaque diagnostics and retains the
//! original absolute stop deadline; it never opens application state or media.

use super::linux;
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::Duration;

pub(crate) const MODE: &str = "--internal-stream-guardian";
const VERSION: u32 = 1;
const DRAIN_BYTES_PER_TURN: usize = 64 * 1024;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Ticket {
    pub(crate) pid: u32,
    start_ticks: u64,
    pub(crate) control_fd: RawFd,
    pub(crate) deadline_ns: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    version: u32,
    main: linux::ProcessIdentity,
    parent_pidfd: RawFd,
    deadline_ns: u64,
    control_fd: RawFd,
    children: Vec<GuardChild>,
    readers: Vec<RawFd>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GuardChild {
    identity: linux::ProcessIdentity,
    pidfd: RawFd,
    ingest_group: bool,
}

/// The live control endpoint is intentionally not cloneable: one controller
/// owns the reader-transfer and final-disarm acknowledgements.
pub(crate) struct Guardian {
    control: tokio::net::UnixStream,
    pidfd: OwnedFd,
    ticket: Ticket,
    done: bool,
}

impl Guardian {
    pub(crate) fn spawn(
        deadline_ns: u64,
        children: &[(linux::ProcessIdentity, bool)],
        readers: &[RawFd],
    ) -> io::Result<Self> {
        if deadline_ns <= linux::monotonic_ns()? {
            return Err(expired());
        }
        let (main, peer) = UnixStream::pair()?;
        main.set_nonblocking(true)?;
        let control = tokio::net::UnixStream::from_std(main)?;
        let main_identity = linux::process_identity(std::process::id())?;
        let parent_pidfd = linux::open_pidfd(main_identity.pid)?;
        let child_fds = children
            .iter()
            .map(|(id, _)| linux::open_pidfd(id.pid))
            .collect::<io::Result<Vec<_>>>()?;
        let config = Config {
            version: VERSION,
            main: main_identity,
            parent_pidfd: parent_pidfd.as_raw_fd(),
            deadline_ns,
            control_fd: peer.as_raw_fd(),
            readers: readers.to_vec(),
            children: children
                .iter()
                .zip(&child_fds)
                .map(|((identity, ingest_group), fd)| GuardChild {
                    identity: *identity,
                    pidfd: fd.as_raw_fd(),
                    ingest_group: *ingest_group,
                })
                .collect(),
        };
        let capsule = linux::seal(&config)?;
        let mut inherited = vec![
            capsule.as_raw_fd(),
            peer.as_raw_fd(),
            parent_pidfd.as_raw_fd(),
        ];
        inherited.extend(child_fds.iter().map(AsRawFd::as_raw_fd));
        inherited.extend(readers);
        let mut command = Command::new("/proc/self/exe");
        #[cfg(not(test))]
        command.arg(MODE).arg(capsule.as_raw_fd().to_string());
        #[cfg(test)]
        command
            .args([
                "--exact",
                "plugins::ffmpeg::handoff::guardian::tests::guardian_fixture",
                "--ignored",
                "--nocapture",
            ])
            .env(
                "BILISTREAM_GUARDIAN_TEST_FD",
                capsule.as_raw_fd().to_string(),
            );
        command
            .env_remove("BILISTREAM_PASSWORD")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: after fork this closure only uses descriptor syscalls. It
        // neither allocates nor touches application locks. The parent retains
        // CLOEXEC on every FD; only the explicit child allowlist is changed.
        unsafe {
            command.pre_exec(move || {
                for fd in &inherited {
                    linux::inheritable(*fd, true)?;
                }
                Ok(())
            });
        }
        let mut child = command.spawn()?;
        drop(peer);
        let initialized = (|| {
            let identity = linux::process_identity(child.id())?;
            let pidfd = linux::open_pidfd(child.id())?;
            Ok::<_, io::Error>((identity, pidfd))
        })();
        let (identity, pidfd) = match initialized {
            Ok(initialized) => initialized,
            Err(error) => {
                let _ = child.kill();
                let _ = std::thread::Builder::new()
                    .name("guardian-reap".into())
                    .spawn(move || {
                        let _ = child.wait();
                    });
                return Err(error);
            }
        };
        let ticket = Ticket {
            pid: child.id(),
            start_ticks: identity.start_ticks,
            control_fd: control.as_raw_fd(),
            deadline_ns,
        };
        // std::process::Child does not kill on drop. This same-PID controller
        // will reap via the verified ticket, including after image replacement.
        drop(child);
        Ok(Self {
            control,
            pidfd,
            ticket,
            done: false,
        })
    }

    pub(crate) fn ticket(&self) -> Ticket {
        self.ticket.clone()
    }
    pub(crate) async fn await_armed(&mut self) -> io::Result<()> {
        use tokio::io::AsyncReadExt;
        let remaining = self
            .ticket
            .deadline_ns
            .saturating_sub(linux::monotonic_ns()?);
        tokio::time::timeout(
            Duration::from_nanos(remaining).min(Duration::from_secs(2)),
            async {
                let mut ack = [0u8];
                self.control.read_exact(&mut ack).await?;
                if ack[0] != b'A' {
                    return Err(invalid());
                }
                Ok(())
            },
        )
        .await
        .map_err(|_| expired())?
    }

    pub(crate) fn adopt(ticket: &Ticket) -> io::Result<Self> {
        let identity = linux::process_identity(ticket.pid)?;
        if identity.parent != std::process::id()
            || identity.start_ticks != ticket.start_ticks
            || ticket.deadline_ns <= linux::monotonic_ns()?
        {
            return Err(expired());
        }
        let pidfd = linux::open_pidfd(ticket.pid)?;
        if !linux::pidfd_alive(&pidfd)? {
            return Err(expired());
        }
        // Validate the descriptor without taking ownership on a bad input.
        let mut kind = 0i32;
        let mut size = std::mem::size_of::<i32>() as libc::socklen_t;
        // SAFETY: kind/size are writable and their lengths are correct.
        let result = unsafe {
            libc::getsockopt(
                ticket.control_fd,
                libc::SOL_SOCKET,
                libc::SO_TYPE,
                (&mut kind as *mut i32).cast(),
                &mut size,
            )
        };
        if result < 0 || kind != libc::SOCK_STREAM {
            return Err(invalid());
        }
        linux::inheritable(ticket.control_fd, false)?;
        // SAFETY: caller transfers this unique inherited socket after validating
        // the sealed capsule's exact descriptor roles; no other owner consumes it.
        let control = unsafe { UnixStream::from_raw_fd(ticket.control_fd) };
        control.set_nonblocking(true)?;
        Ok(Self {
            control: tokio::net::UnixStream::from_std(control)?,
            pidfd,
            ticket: ticket.clone(),
            done: false,
        })
    }

    pub(crate) async fn pause_readers(&mut self) -> io::Result<()> {
        self.command(b'P').await
    }

    pub(crate) async fn disarm(&mut self) -> io::Result<()> {
        if self.ticket.deadline_ns <= linux::monotonic_ns()? {
            return Err(expired());
        }
        self.command(b'D').await?;
        self.done = true;
        self.reap().await;
        Ok(())
    }

    async fn command(&mut self, byte: u8) -> io::Result<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        if self.done {
            return Err(invalid());
        }
        let remaining = self
            .ticket
            .deadline_ns
            .saturating_sub(linux::monotonic_ns()?);
        let timeout = Duration::from_nanos(remaining).min(Duration::from_secs(2));
        tokio::time::timeout(timeout, async {
            self.control.write_all(&[byte]).await?;
            let mut ack = [0u8];
            self.control.read_exact(&mut ack).await?;
            if ack[0] != byte {
                return Err(expired());
            }
            Ok(())
        })
        .await
        .map_err(|_| expired())?
    }

    /// Called only after the controller has signalled every media child/group.
    /// Join guardian before reaping an ingest leader, so its numeric PGID cannot
    /// be reused while another cleanup owner may still signal that group.
    pub(crate) async fn finish_stopped(&mut self) {
        if !self.done {
            let _ = linux::signal_pidfd(&self.pidfd, libc::SIGKILL);
            self.done = true;
        }
        self.reap().await;
    }

    async fn reap(&self) {
        let mut status = 0;
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        loop {
            // SAFETY: this exact original child belongs to the same main PID.
            let result =
                unsafe { libc::waitpid(self.ticket.pid as i32, &mut status, libc::WNOHANG) };
            if result > 0
                || result < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted
            {
                break;
            }
            if std::time::Instant::now() >= deadline {
                let _ = linux::signal_pidfd(&self.pidfd, libc::SIGKILL);
                let pid = self.ticket.pid;
                let _ = std::thread::Builder::new()
                    .name("guardian-reap".into())
                    .spawn(move || {
                        let mut status = 0;
                        // SAFETY: pid is the unreaped child owned by this main.
                        unsafe {
                            libc::waitpid(pid as i32, &mut status, 0);
                        }
                    });
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "保流守护协议无效")
}
fn expired() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "保流交接期限已到")
}

/// Invoked by the executable before its normal runtime/Store initialization.
/// A malformed descriptor returns an error without starting application services.
pub(crate) fn run(fd: RawFd) -> io::Result<()> {
    let config: Config = linux::read_sealed(fd)?;
    // SAFETY: getppid has no arguments and observes this helper's actual parent.
    let parent = unsafe { libc::getppid() as u32 };
    if config.version != VERSION
        || config.children.is_empty()
        || config.children.len() > 3
        || config.readers.len() != config.children.len()
        || config.main.pid != parent
        || config.deadline_ns <= linux::monotonic_ns()?
    {
        return Err(invalid());
    }
    run_validated(config)
}

fn run_validated(config: Config) -> io::Result<()> {
    let actual_main = linux::process_identity(config.main.pid)?;
    if actual_main.start_ticks != config.main.start_ticks {
        return Err(invalid());
    }
    let mut fds = std::collections::HashSet::new();
    for fd in std::iter::once(config.control_fd)
        .chain(std::iter::once(config.parent_pidfd))
        .chain(config.children.iter().map(|child| child.pidfd))
        .chain(config.readers.iter().copied())
    {
        if fd < 3 || !fds.insert(fd) {
            return Err(invalid());
        }
    }
    for child in &config.children {
        let actual = linux::process_identity(child.identity.pid)?;
        if actual.parent != config.main.pid
            || actual.start_ticks != child.identity.start_ticks
            || child.ingest_group && actual.group != actual.pid
        {
            return Err(invalid());
        }
    }
    join_ingest_group(&config)?;
    for fd in &config.readers {
        // SAFETY: these validated inherited descriptors remain open in helper.
        let fd = unsafe { std::os::fd::BorrowedFd::borrow_raw(*fd) };
        linux::nonblocking(&fd)?;
    }
    // SAFETY: this is the unique inherited guardian endpoint, not main's end.
    let mut control = unsafe { UnixStream::from_raw_fd(config.control_fd) };
    control.set_nonblocking(true)?;
    if control.write_all(b"A").is_err() {
        fence(&config);
        return Err(invalid());
    }
    let mut armed = ArmedGuard {
        config: &config,
        disarmed: false,
    };
    let mut readers_paused = false;
    let mut buffer = [0u8; 8192];
    let mut polling = Vec::with_capacity(config.readers.len() + 2);
    polling.push(libc::pollfd {
        fd: control.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    });
    polling.push(libc::pollfd {
        fd: config.parent_pidfd,
        events: libc::POLLIN,
        revents: 0,
    });
    polling.extend(config.readers.iter().map(|fd| libc::pollfd {
        fd: *fd,
        events: libc::POLLIN,
        revents: 0,
    }));
    loop {
        let now = linux::monotonic_ns()?;
        if now >= config.deadline_ns {
            return Err(expired());
        }
        let timeout = ((config.deadline_ns - now) / 1_000_000).min(100) as i32;
        // SAFETY: polling is a contiguous writable pollfd array of this length.
        let result =
            unsafe { libc::poll(polling.as_mut_ptr(), polling.len() as libc::nfds_t, timeout) };
        if result < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(io::Error::last_os_error());
        }
        if linux::monotonic_ns()? >= config.deadline_ns || polling[1].revents != 0 {
            return Err(expired());
        }
        // Control and expiry always precede a bounded amount of opaque drain.
        if polling[0].revents != 0 {
            let mut command = [0u8];
            match control.read(&mut command) {
                Ok(1) => match command[0] {
                    b'P' => {
                        readers_paused = true;
                        polling.truncate(2);
                        control.write_all(b"P")?;
                    }
                    b'D' if readers_paused && linux::monotonic_ns()? < config.deadline_ns => {
                        control.write_all(b"D")?;
                        armed.disarmed = true;
                        return Ok(());
                    }
                    _ => {
                        return Err(invalid());
                    }
                },
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                _ => {
                    return Err(invalid());
                }
            }
        }
        if readers_paused {
            continue;
        }
        let mut budget = DRAIN_BYTES_PER_TURN;
        for reader in polling.iter().skip(2) {
            if reader.revents & libc::POLLIN == 0 {
                continue;
            }
            while budget > 0 {
                let size = buffer.len().min(budget);
                // SAFETY: fixed writable buffer, nonblocking inherited pipe FD.
                let read = unsafe { libc::read(reader.fd, buffer.as_mut_ptr().cast(), size) };
                if read <= 0 {
                    break;
                }
                budget -= read as usize;
            }
            if budget == 0 {
                break;
            }
        }
    }
}

fn join_ingest_group(config: &Config) -> io::Result<()> {
    let mut groups = config.children.iter().filter(|child| child.ingest_group);
    let Some(ingest) = groups.next() else {
        return Ok(());
    };
    if groups.next().is_some() {
        return Err(invalid());
    }
    let group = ingest.identity.pid as libc::pid_t;
    // SAFETY: getsid observes the two process identities, while setpgid only
    // changes this guardian's group. Ingest is created in the main's session.
    unsafe {
        let session = libc::getsid(0);
        if session < 0 || libc::getsid(group) != session {
            return Err(invalid());
        }
        if libc::setpgid(0, group) != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    // Revalidate after joining: a stale numeric PID must never grant group
    // authority. Our own membership now pins this original PGID until exit,
    // even if its leader exits and init reaps it after the main process dies.
    let actual = linux::process_identity(ingest.identity.pid)?;
    if actual.parent != config.main.pid
        || actual.start_ticks != ingest.identity.start_ticks
        || actual.group != ingest.identity.pid
    {
        return Err(invalid());
    }
    Ok(())
}

fn fence(config: &Config) {
    // Signal every original publisher/cache first: the final ingest-group kill
    // also kills this guardian, whose membership pins that group's identity.
    for child in &config.children {
        // SAFETY: child pidfd is inherited and remains open until helper exit.
        let fd = unsafe { std::os::fd::BorrowedFd::borrow_raw(child.pidfd) };
        let _ = linux::signal_pidfd(&fd, libc::SIGKILL);
    }
    if let Some(ingest) = config.children.iter().find(|child| child.ingest_group) {
        // SAFETY: join_ingest_group verified the original leader before Armed.
        // This process remains a group member, so its numeric PGID cannot have
        // been reused even after the ingest leader vanished. Never target the
        // main/screen group, and never reap a media child in this helper.
        unsafe {
            if libc::getpgrp() == ingest.identity.pid as libc::pid_t {
                libc::kill(-(ingest.identity.pid as libc::pid_t), libc::SIGKILL);
            }
        }
    }
}

struct ArmedGuard<'a> {
    config: &'a Config,
    disarmed: bool,
}

impl Drop for ArmedGuard<'_> {
    fn drop(&mut self) {
        if !self.disarmed {
            fence(self.config);
        }
    }
}

#[cfg(test)]
mod tests;
