//! The supervisor retains an explicit pipe capability beside each parser task.
//! A restart first cancels and joins parsers, then gives those pipes to guardian.

use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, ReadBuf};

pub(in crate::plugins::ffmpeg) struct Reader {
    pub(in crate::plugins::ffmpeg) fd: OwnedFd,
    pub(in crate::plugins::ffmpeg) log: super::super::ChildLogContext,
    pub(in crate::plugins::ffmpeg) level: String,
}

impl Reader {
    pub(in crate::plugins::ffmpeg) fn new(
        stderr: &tokio::process::ChildStderr,
        log: super::super::ChildLogContext,
        level: String,
    ) -> io::Result<Self> {
        Ok(Self {
            fd: super::linux::duplicate(stderr)?,
            log,
            level,
        })
    }

    pub(in crate::plugins::ffmpeg) fn start(&self) -> io::Result<tokio::task::JoinHandle<()>> {
        let pipe = Pipe::new(super::linux::duplicate(&self.fd)?)?;
        let log = self.log.clone();
        let level = self.level.clone();
        Ok(tokio::spawn(async move {
            super::super::monitor_ffmpeg_stderr_inner(
                &super::super::FFMPEG_SUPERVISOR,
                pipe,
                &level,
                log,
                true,
            )
            .await;
        }))
    }
}

struct Pipe(tokio::io::unix::AsyncFd<OwnedFd>);

impl Pipe {
    fn new(fd: OwnedFd) -> io::Result<Self> {
        super::linux::nonblocking(&fd)?;
        Ok(Self(tokio::io::unix::AsyncFd::new(fd)?))
    }
}

impl AsyncRead for Pipe {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        output: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        loop {
            let mut ready = std::task::ready!(self.0.poll_read_ready(cx))?;
            let result = ready.try_io(|fd| {
                let buffer = output.initialize_unfilled();
                // SAFETY: buffer is valid for its advertised writable length;
                // fd remains owned by AsyncFd and O_NONBLOCK avoids blocking.
                let count =
                    unsafe { libc::read(fd.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) };
                if count < 0 {
                    return Err(io::Error::last_os_error());
                }
                output.advance(count as usize);
                Ok(())
            });
            if let Ok(result) = result {
                return Poll::Ready(result);
            }
        }
    }
}
