//! Small Linux ownership primitives shared by handoff and its guardian.

use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};

pub(crate) const CAPSULE_LIMIT: usize = 256 * 1024;

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProcessIdentity {
    pub(crate) pid: u32,
    pub(crate) parent: u32,
    pub(crate) group: u32,
    pub(crate) start_ticks: u64,
}

pub(crate) fn process_identity(pid: u32) -> io::Result<ProcessIdentity> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat"))?;
    let fields: Vec<_> = text
        .rsplit_once(')')
        .ok_or_else(invalid)?
        .1
        .split_whitespace()
        .collect();
    let number = |index: usize| -> io::Result<u64> {
        fields
            .get(index)
            .ok_or_else(invalid)?
            .parse()
            .map_err(|_| invalid())
    };
    Ok(ProcessIdentity {
        pid,
        parent: number(1)?.try_into().map_err(|_| invalid())?,
        group: number(2)?.try_into().map_err(|_| invalid())?,
        start_ticks: number(19)?,
    })
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "保流交接描述无效")
}

pub(crate) fn monotonic_ns() -> io::Result<u64> {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: the pointer refers to a valid timespec; this clock is shared by
    // every process in the same boot and is unaffected by wall-clock changes.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) } != 0 {
        return Err(io::Error::last_os_error());
    }
    u64::try_from(time.tv_sec)
        .ok()
        .and_then(|seconds| seconds.checked_mul(1_000_000_000))
        .and_then(|base| base.checked_add(time.tv_nsec as u64))
        .ok_or_else(invalid)
}

pub(crate) fn open_pidfd(pid: u32) -> io::Result<OwnedFd> {
    // SAFETY: pidfd_open takes integer values and returns a new owned descriptor.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: successful pidfd_open transfers one fresh descriptor to us.
    Ok(unsafe { OwnedFd::from_raw_fd(fd as RawFd) })
}

pub(crate) fn signal_pidfd(fd: &impl AsRawFd, signal: i32) -> io::Result<()> {
    // SAFETY: this references a live owned descriptor, with no userspace siginfo.
    let result = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            fd.as_raw_fd(),
            signal,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
    };
    if result == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        Ok(())
    } else {
        Err(error)
    }
}

pub(crate) fn duplicate(fd: &impl AsRawFd) -> io::Result<OwnedFd> {
    // SAFETY: fcntl duplicates an open descriptor, always retaining CLOEXEC.
    let copy = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 3) };
    if copy < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fcntl returned a new, independently owned descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(copy) })
}

pub(crate) fn inheritable(fd: RawFd, inherit: bool) -> io::Result<()> {
    // SAFETY: integer descriptor operation; caller retains ownership.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    let flags = if inherit {
        flags & !libc::FD_CLOEXEC
    } else {
        flags | libc::FD_CLOEXEC
    };
    // SAFETY: no borrowed memory is passed to this descriptor operation.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, flags) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) fn nonblocking(fd: &impl AsRawFd) -> io::Result<()> {
    // SAFETY: descriptor is borrowed for the duration of these operations.
    let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: only O_NONBLOCK is added to the current flags.
    if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) fn seal<T: Serialize>(value: &T) -> io::Result<File> {
    let bytes = serde_json::to_vec(value).map_err(|_| invalid())?;
    if bytes.len() > CAPSULE_LIMIT {
        return Err(invalid());
    }
    // SAFETY: constant nul-terminated name and valid flags; result is fresh.
    let fd = unsafe {
        libc::memfd_create(
            c"bilistream-handoff".as_ptr(),
            libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: successful memfd_create transfers ownership of fd.
    let mut file = unsafe { File::from_raw_fd(fd) };
    file.write_all(&bytes)?;
    file.seek(SeekFrom::Start(0))?;
    let seals = libc::F_SEAL_WRITE | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL;
    // SAFETY: memfd sealing does not access userspace buffers.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_ADD_SEALS, seals) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(file)
}

/// Reads a caller-owned sealed descriptor without taking or closing ownership.
/// No path or unsealed ordinary file can stand in for a handoff capability.
pub(crate) fn read_sealed<T: for<'de> Deserialize<'de>>(fd: RawFd) -> io::Result<T> {
    if fd < 3 {
        return Err(invalid());
    }
    // SAFETY: fcntl validates the numeric descriptor before it is borrowed.
    let seals = unsafe { libc::fcntl(fd, libc::F_GET_SEALS) };
    let required = libc::F_SEAL_WRITE | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL;
    if seals < 0 || seals & required != required {
        return Err(invalid());
    }
    // SAFETY: validated open descriptor is borrowed, not owned, for duplication.
    let borrowed = unsafe { BorrowedFd::borrow_raw(fd) };
    let mut file = File::from(duplicate(&borrowed)?);
    let size = file.metadata()?.len();
    if size == 0 || size > CAPSULE_LIMIT as u64 {
        return Err(invalid());
    }
    file.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::with_capacity(size as usize);
    file.take(CAPSULE_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)?;
    serde_json::from_slice(&bytes).map_err(|_| invalid())
}

pub(crate) fn pidfd_alive(fd: &impl AsRawFd) -> io::Result<bool> {
    let mut descriptor = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: writable pollfd, one element, zero timeout.
    let result = unsafe { libc::poll(&mut descriptor, 1, 0) };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(result == 0)
}

pub(crate) fn validate_pipe(fd: RawFd) -> io::Result<()> {
    let mut metadata = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: fstat initializes the provided stat on success.
    if unsafe { libc::fstat(fd, metadata.as_mut_ptr()) } != 0 {
        return Err(invalid());
    }
    // SAFETY: fstat succeeded and initialized metadata.
    let metadata = unsafe { metadata.assume_init() };
    // SAFETY: integer descriptor operation, no pointers.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if metadata.st_mode & libc::S_IFMT != libc::S_IFIFO
        || flags < 0
        || flags & libc::O_ACCMODE != libc::O_RDONLY
    {
        return Err(invalid());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capsule_is_bounded_sealed_and_cannot_be_modified() {
        let mut capsule = seal(&vec!["private"; 32]).unwrap();
        let value: Vec<String> = read_sealed(capsule.as_raw_fd()).unwrap();
        assert_eq!(value.len(), 32);
        assert!(capsule.write_all(b"change").is_err());
        assert!(seal(&"x".repeat(CAPSULE_LIMIT)).is_err());
        let file = File::open("/dev/null").unwrap();
        assert!(read_sealed::<Vec<String>>(file.as_raw_fd()).is_err());
    }
}
