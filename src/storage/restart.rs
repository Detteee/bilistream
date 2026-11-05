//! The installation stays exclusive while only its process image is replaced.
//! No database connection or encryption key crosses this boundary.

use super::{Job, Store};
use std::io;
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc, TryLockError};
use std::time::{Duration, Instant};

/// While held, every accepted write has completed and new writes refuse.
/// An exec discards this guard without Drop; a returned error/drop resumes the
/// original controller. The Store itself must not be dropped/unlocked for exec.
pub(crate) struct RestartPause {
    store: Arc<Store>,
}

impl Drop for RestartPause {
    fn drop(&mut self) {
        self.store.restart_paused.store(false, Ordering::Release);
    }
}

fn timeout() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "等待数据库写入完成超时")
}

impl Store {
    /// Blocking admission/barrier; call on a blocking worker, not a Tokio task.
    pub(crate) fn pause_for_restart(
        self: &Arc<Self>,
        budget: Duration,
    ) -> io::Result<RestartPause> {
        let deadline = Instant::now().checked_add(budget).ok_or_else(timeout)?;
        let sender = loop {
            match self.sender.try_lock() {
                Ok(sender) => break sender,
                Err(TryLockError::Poisoned(_)) => {
                    return Err(io::Error::other("数据库工作线程不可用"));
                }
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(TryLockError::WouldBlock) => return Err(timeout()),
            }
        };
        if self.restart_paused.swap(true, Ordering::AcqRel) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "数据库已在准备重启",
            ));
        }
        let pause = RestartPause {
            store: Arc::clone(self),
        };
        let sender = sender
            .as_ref()
            .ok_or_else(|| io::Error::other("数据库已关闭"))?;
        let (ack, received) = mpsc::sync_channel(1);
        let mut barrier: Job = Box::new(move |_, _, _, _| {
            let _ = ack.send(());
        });
        loop {
            match sender.try_send(barrier) {
                Ok(()) => break,
                Err(mpsc::TrySendError::Full(job)) if Instant::now() < deadline => {
                    barrier = job;
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(mpsc::TrySendError::Full(_)) => return Err(timeout()),
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    return Err(io::Error::other("数据库工作线程已停止"));
                }
            }
        }
        // The sender mutex guards admission. The queued barrier follows every
        // admitted job, whose reply occurs only after its cache publication.
        received
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| timeout())?;
        Ok(pause)
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::super::{Store, GLOBAL, INITIALIZING};
    use std::fs::{self, File};
    use std::io;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    struct InheritedLock {
        file: File,
        data_dir: PathBuf,
    }

    static INHERITED: Mutex<Option<InheritedLock>> = Mutex::new(None);

    fn validate(file: &File, data_dir: &Path) -> io::Result<PathBuf> {
        let data_dir = data_dir.canonicalize()?;
        let expected = fs::symlink_metadata(data_dir.join("instance.lock"))?;
        let actual = file.metadata()?;
        // SAFETY: geteuid has no parameters or memory ownership requirements.
        let uid = unsafe { libc::geteuid() };
        if !expected.is_file()
            || !actual.is_file()
            || actual.dev() != expected.dev()
            || actual.ino() != expected.ino()
            || actual.uid() != uid
            || actual.mode() & 0o077 != 0
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "重启存储锁身份无效",
            ));
        }
        // Make the adopted descriptor private again before the runtime can
        // spawn probes/helpers; only the final exec allowlist removes CLOEXEC.
        // SAFETY: this owned File remains open during the fcntl calls.
        let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFD) };
        if flags < 0
            || unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, flags | libc::FD_CLOEXEC) } < 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(data_dir)
    }

    /// Install only after the private handoff was authenticated, and before the
    /// first Store/global read. This is ownership transfer, not a lock bypass.
    pub(crate) fn install_restart_lock(file: File, expected_data_dir: PathBuf) -> io::Result<()> {
        let _initializing = INITIALIZING
            .lock()
            .map_err(|_| io::Error::other("数据库初始化不可用"))?;
        if GLOBAL.get().is_some() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "数据库已初始化",
            ));
        }
        let data_dir = validate(&file, &expected_data_dir)?;
        let mut inherited = INHERITED
            .lock()
            .map_err(|_| io::Error::other("重启存储锁不可用"))?;
        if inherited.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "重启存储锁已登记",
            ));
        }
        *inherited = Some(InheritedLock { file, data_dir });
        Ok(())
    }

    pub(in crate::storage) fn take_restart_lock(data_dir: &Path) -> io::Result<Option<File>> {
        let mut inherited = INHERITED
            .lock()
            .map_err(|_| io::Error::other("重启存储锁不可用"))?;
        let Some(lock) = inherited.as_ref() else {
            return Ok(None);
        };
        if lock.data_dir != data_dir.canonicalize()? {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "重启数据目录不匹配",
            ));
        }
        validate(&lock.file, data_dir)?;
        Ok(inherited.take().map(|lock| lock.file))
    }

    impl Store {
        /// Duplicate the same open-file-description with CLOEXEC set. Retain
        /// this Store through exec: InstanceLock::drop explicitly unlocks it.
        pub(crate) fn export_restart_lock(&self) -> io::Result<File> {
            let file = self._instance.0.try_clone()?;
            validate(&file, &self.data_dir)?;
            Ok(file)
        }
    }

    #[cfg(test)]
    mod tests;
}

#[cfg(target_os = "linux")]
pub(crate) use linux::install_restart_lock;
#[cfg(target_os = "linux")]
pub(super) use linux::take_restart_lock;

#[cfg(test)]
mod tests;
