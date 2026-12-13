//! Owned child handles. Only children inherited by same-PID exec use pidfds;
//! ordinary launches retain Tokio's cancellation and reaping behavior.

use std::io;
use std::process::ExitStatus;
use tokio::process::Child;

pub(super) struct ManagedChild {
    handle: ChildHandle,
    termination_requested: bool,
}

enum ChildHandle {
    Tokio(Child),
    #[cfg(target_os = "linux")]
    Inherited(InheritedChild),
}

impl From<Child> for ManagedChild {
    fn from(child: Child) -> Self {
        Self {
            handle: ChildHandle::Tokio(child),
            termination_requested: false,
        }
    }
}

impl ManagedChild {
    pub(super) fn id(&self) -> Option<u32> {
        match &self.handle {
            ChildHandle::Tokio(child) => child.id(),
            #[cfg(target_os = "linux")]
            ChildHandle::Inherited(child) => child.status.is_none().then_some(child.pid),
        }
    }

    pub(super) fn start_kill(&mut self) -> io::Result<()> {
        if self.try_wait()?.is_some() {
            return Ok(());
        }
        match &mut self.handle {
            ChildHandle::Tokio(child) => child.start_kill(),
            #[cfg(target_os = "linux")]
            ChildHandle::Inherited(child) => child.signal(libc::SIGKILL),
        }?;
        self.termination_requested = true;
        Ok(())
    }

    pub(super) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        match &mut self.handle {
            ChildHandle::Tokio(child) => child.try_wait(),
            #[cfg(target_os = "linux")]
            ChildHandle::Inherited(child) => child.try_wait(),
        }
    }

    pub(super) async fn wait(&mut self) -> io::Result<ExitStatus> {
        match &mut self.handle {
            ChildHandle::Tokio(child) => child.wait().await,
            #[cfg(target_os = "linux")]
            ChildHandle::Inherited(child) => loop {
                if let Some(status) = child.try_wait()? {
                    break Ok(status);
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            },
        }
    }

    pub(super) async fn kill(&mut self) -> io::Result<()> {
        self.kill_with_status().await.map(|_| ())
    }

    pub(super) async fn kill_with_status(&mut self) -> io::Result<(ExitStatus, bool)> {
        if let Some(status) = self.try_wait()? {
            return Ok((status, self.terminated_by_supervisor(&status)));
        }
        if let Err(error) = self.start_kill() {
            if let Some(status) = self.try_wait()? {
                return Ok((status, self.terminated_by_supervisor(&status)));
            }
            return Err(error);
        }
        let status = self.wait().await?;
        Ok((status, self.terminated_by_supervisor(&status)))
    }

    fn terminated_by_supervisor(&self, status: &ExitStatus) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            self.termination_requested && status.signal() == Some(libc::SIGKILL)
        }
        #[cfg(not(unix))]
        {
            let _ = status;
            self.termination_requested
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn inherit(pid: u32, start_ticks: u64) -> io::Result<Self> {
        let pidfd = super::handoff::linux::open_pidfd(pid)?;
        let identity = super::handoff::linux::process_identity(pid)?;
        if identity.parent != std::process::id()
            || identity.start_ticks != start_ticks
            || !super::handoff::linux::pidfd_alive(&pidfd)?
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "继承子进程身份不匹配",
            ));
        }
        Ok(Self {
            handle: ChildHandle::Inherited(InheritedChild {
                pid,
                pidfd,
                status: None,
            }),
            termination_requested: false,
        })
    }
}

#[cfg(target_os = "linux")]
pub(super) struct InheritedChild {
    pid: u32,
    pidfd: std::os::fd::OwnedFd,
    status: Option<ExitStatus>,
}

#[cfg(target_os = "linux")]
impl InheritedChild {
    fn signal(&self, signal: i32) -> io::Result<()> {
        if self.status.is_some() {
            return Ok(());
        }
        super::handoff::linux::signal_pidfd(&self.pidfd, signal)
    }

    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        use std::os::unix::process::ExitStatusExt;
        if self.status.is_some() {
            return Ok(self.status);
        }
        let mut status = 0;
        // SAFETY: a verified inherited child remains our child across exec;
        // `status` is a writable integer and WNOHANG never blocks this thread.
        let result = unsafe { libc::waitpid(self.pid as libc::pid_t, &mut status, libc::WNOHANG) };
        if result < 0 {
            return Err(io::Error::last_os_error());
        }
        if result > 0 {
            self.status = Some(ExitStatus::from_raw(status));
        }
        Ok(self.status)
    }
}

#[cfg(target_os = "linux")]
impl Drop for InheritedChild {
    fn drop(&mut self) {
        if self.status.is_some() {
            return;
        }
        let _ = self.signal(libc::SIGKILL);
        let pid = self.pid;
        // Reap independently of the caller's cancellation. Killing comes first;
        // this thread owns no application locks or restart authority.
        let _ = std::thread::Builder::new()
            .name("relay-reap".into())
            .spawn(move || {
                let mut status = 0;
                loop {
                    // SAFETY: only this owned child is reaped, never a process group.
                    let result = unsafe { libc::waitpid(pid as libc::pid_t, &mut status, 0) };
                    if result >= 0
                        || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted
                    {
                        break;
                    }
                }
            });
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    #[tokio::test]
    async fn inherited_child_reuses_identity_and_reaps_after_kill() {
        let original = Command::new("sleep")
            .arg("300")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = original.id();
        let identity = crate::plugins::ffmpeg::handoff::linux::process_identity(pid).unwrap();
        // std Child has no kill-on-drop; native handle takes over this same child.
        drop(original);
        let mut adopted = ManagedChild::inherit(pid, identity.start_ticks).unwrap();
        assert_eq!(adopted.id(), Some(pid));
        assert!(adopted.try_wait().unwrap().is_none());
        adopted.kill().await.unwrap();
        assert!(adopted.try_wait().unwrap().is_some());
        assert_eq!(adopted.id(), None);
        assert!(crate::plugins::ffmpeg::handoff::linux::process_identity(pid).is_err());
    }

    #[tokio::test]
    async fn inherited_child_keeps_signal_origin_until_reaped() {
        let original = Command::new("sleep")
            .arg("300")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = original.id();
        let identity = crate::plugins::ffmpeg::handoff::linux::process_identity(pid).unwrap();
        drop(original);
        let mut adopted = ManagedChild::inherit(pid, identity.start_ticks).unwrap();
        adopted.start_kill().unwrap();
        let observed = adopted.wait().await.unwrap();
        let (status, terminated) = adopted.kill_with_status().await.unwrap();
        assert_eq!(status, observed);
        assert!(!status.success());
        assert!(terminated);
        assert_eq!(adopted.id(), None);
    }

    #[tokio::test]
    async fn natural_nonzero_exit_keeps_its_cause_after_a_late_stop() {
        let mut command = tokio::process::Command::new("sh");
        command.args(["-c", "exit 7"]).kill_on_drop(true);
        let mut child = ManagedChild::from(command.spawn().unwrap());
        assert_eq!(child.wait().await.unwrap().code(), Some(7));
        child.start_kill().unwrap();
        let (status, terminated) = child.kill_with_status().await.unwrap();
        assert_eq!(status.code(), Some(7));
        assert!(!terminated);
    }

    #[test]
    fn inherited_child_refuses_wrong_starttime_without_signalling_process() {
        let mut original = Command::new("sleep").arg("300").spawn().unwrap();
        let identity =
            crate::plugins::ffmpeg::handoff::linux::process_identity(original.id()).unwrap();
        assert!(ManagedChild::inherit(original.id(), identity.start_ticks + 1).is_err());
        assert!(original.try_wait().unwrap().is_none());
        original.kill().unwrap();
        original.wait().unwrap();
    }
}
