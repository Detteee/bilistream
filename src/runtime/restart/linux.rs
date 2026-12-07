use super::set_status;
#[cfg(any(test, not(feature = "tauri-build")))]
use super::supported;
use crate::plugins::ffmpeg::{self, handoff};
use handoff::linux as os;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::ffi::{CString, OsStr};
use std::fs::File;
use std::io;
#[cfg(any(test, not(feature = "tauri-build")))]
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
#[cfg(any(test, not(feature = "tauri-build")))]
use std::os::unix::process::CommandExt;
#[cfg(any(test, not(feature = "tauri-build")))]
use std::path::Path;
use std::path::PathBuf;
#[cfg(any(test, not(feature = "tauri-build")))]
use std::process::{Command, Stdio};
#[cfg(any(test, not(feature = "tauri-build")))]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::sync::Notify;

mod relay;
pub(in crate::runtime) use relay::ResumedRelay;

const CAPSULE_ENV: &str = "BILISTREAM_STREAM_RESTART_FD";
const PROBE_MODE: &str = "--internal-stream-restart-capability";
#[cfg(any(test, not(feature = "tauri-build")))]
const REQUEST_BUDGET: Duration = Duration::from_secs(5);
const STORE_BUDGET: Duration = Duration::from_secs(2);
static REQUESTED: Notify = Notify::const_new();
static BUSY: AtomicBool = AtomicBool::new(false);
#[cfg(any(test, not(feature = "tauri-build")))]
static NEXT_REQUEST: AtomicU64 = AtomicU64::new(0);
static REQUEST: Mutex<Option<Intent>> = Mutex::new(None);
static PENDING: Mutex<Option<Pending>> = Mutex::new(None);
static RESUMED: Mutex<Option<ResumedRelay>> = Mutex::new(None);

fn error(kind: io::ErrorKind, text: &'static str) -> io::Error {
    io::Error::new(kind, text)
}
fn invalid() -> io::Error {
    error(io::ErrorKind::InvalidData, "保流重启交接状态无效")
}
fn failed() -> io::Error {
    error(io::ErrorKind::Other, "程序重启未完成")
}

pub(crate) struct PinnedCandidate {
    file: File,
    device: u64,
    inode: u64,
}

impl PinnedCandidate {
    fn installed(&self) -> io::Result<PathBuf> {
        let spec = crate::webui::restart::restart_spec().map_err(|_| invalid())?;
        let path = PathBuf::from(&spec.exe);
        let path = if path.is_absolute() {
            path
        } else {
            spec.cwd.join(path)
        };
        let metadata = path.metadata()?;
        if metadata.dev() != self.device || metadata.ino() != self.inode || !metadata.is_file() {
            return Err(error(
                io::ErrorKind::InvalidData,
                "已安装程序与预检目标不一致",
            ));
        }
        Ok(path)
    }
}

#[cfg(any(test, not(feature = "tauri-build")))]
struct ProbeProcess(std::process::Child);

#[cfg(any(test, not(feature = "tauri-build")))]
impl Drop for ProbeProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Synchronous bounded probe for the updater's staging worker. The executable
/// stays pinned through atomic promotion and is the exact inode finally exec'd.
#[cfg(any(test, not(feature = "tauri-build")))]
pub(crate) fn preflight_candidate(path: &Path) -> io::Result<PinnedCandidate> {
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.mode() & 0o111 == 0 {
        return Err(invalid());
    }
    let fd = file.as_raw_fd();
    let mut command = Command::new(format!("/proc/self/fd/{fd}"));
    command
        .arg(PROBE_MODE)
        .env_remove("BILISTREAM_PASSWORD")
        .env_remove(CAPSULE_ENV)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // SAFETY: only the immutable candidate fd crosses into this probe. No app
    // locks/allocations or secret descriptors are touched after fork.
    unsafe {
        command.pre_exec(move || os::inheritable(fd, true));
    }
    let mut probe = ProbeProcess(command.spawn()?);
    let mut stdout = probe.0.stdout.take().ok_or_else(invalid)?;
    os::nonblocking(&stdout)?;
    let mut reply = Vec::new();
    let deadline = Instant::now() + REQUEST_BUDGET;
    loop {
        let mut buffer = [0u8; 1024];
        match stdout.read(&mut buffer) {
            Ok(count) => {
                reply.extend_from_slice(&buffer[..count]);
                if reply.len() > 1024 {
                    return Err(invalid());
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => {
                return Err(error);
            }
        }
        if let Some(status) = probe.0.try_wait()? {
            loop {
                match stdout.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(count) => {
                        reply.extend_from_slice(&buffer[..count]);
                        if reply.len() > 1024 {
                            return Err(invalid());
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    Err(error) => return Err(error),
                }
            }
            let expected = format!("bilistream-stream-restart:{}\n", handoff::PROTOCOL_VERSION);
            if !status.success() || reply != expected.as_bytes() {
                return Err(error(io::ErrorKind::Unsupported, "目标版本不支持保流重启"));
            }
            break;
        }
        if Instant::now() >= deadline {
            return Err(error(io::ErrorKind::TimedOut, "目标程序预检超时"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(PinnedCandidate {
        file,
        device: metadata.dev(),
        inode: metadata.ino(),
    })
}

struct Intent {
    request_id: u64,
    candidate: PinnedCandidate,
    _admission: RestartAdmission,
}
pub(crate) struct RestartAdmission;
impl Drop for RestartAdmission {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Release);
    }
}
#[cfg(any(test, not(feature = "tauri-build")))]
fn admission() -> io::Result<RestartAdmission> {
    if !supported() {
        return Err(error(
            io::ErrorKind::Unsupported,
            "当前启动方式不支持保流重启",
        ));
    }
    // Early startup publishes this state before creating services. Serialize
    // its final success/failure publication with request admission so the new
    // image cannot start another restart/update while it still owns a handoff.
    let status = super::STATE
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if status.state == "adopting" {
        return Err(error(
            io::ErrorKind::WouldBlock,
            "正在接管原推流，请稍后重试",
        ));
    }
    BUSY.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .map_err(|_| error(io::ErrorKind::WouldBlock, "程序重启正在进行中"))?;
    drop(status);
    Ok(RestartAdmission)
}

#[cfg(any(test, not(feature = "tauri-build")))]
pub(crate) async fn request() -> io::Result<()> {
    let admission = admission()?;
    set_status("preparing", false, None);
    let candidate = match tokio::task::spawn_blocking(|| {
        let spec = crate::webui::restart::restart_spec().map_err(|_| invalid())?;
        let path = Path::new(&spec.exe);
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            spec.cwd.join(path)
        };
        preflight_candidate(&path)
    })
    .await
    {
        Ok(Ok(candidate)) => candidate,
        Ok(Err(error)) => {
            set_status("failed", false, Some("目标程序预检失败"));
            return Err(error);
        }
        Err(_) => {
            set_status("failed", false, Some("目标程序预检失败"));
            return Err(failed());
        }
    };
    enqueue(candidate, admission).await
}

#[cfg(any(test, not(feature = "tauri-build")))]
pub(crate) fn reserve_update_restart() -> io::Result<RestartAdmission> {
    admission()
}

#[cfg(any(test, not(feature = "tauri-build")))]
pub(crate) async fn request_candidate_with(
    candidate: PinnedCandidate,
    admission: RestartAdmission,
) -> io::Result<()> {
    enqueue(candidate, admission).await
}

#[cfg(any(test, not(feature = "tauri-build")))]
async fn enqueue(candidate: PinnedCandidate, admission: RestartAdmission) -> io::Result<()> {
    if let Err(error) = candidate.installed() {
        set_status("failed", false, Some("程序重启请求失败"));
        return Err(error);
    }
    let request_id = NEXT_REQUEST.fetch_add(1, Ordering::Relaxed);
    *REQUEST.lock().unwrap_or_else(|error| error.into_inner()) = Some(Intent {
        request_id,
        candidate,
        _admission: admission,
    });
    set_status("accepted", false, None);
    REQUESTED.notify_one();
    // Accepted restart belongs to the runtime, not to the HTTP request future.
    tokio::spawn(async move {
        let deadline = Instant::now() + REQUEST_BUDGET;
        loop {
            if REQUEST
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .as_ref()
                .is_none_or(|intent| intent.request_id != request_id)
            {
                return;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            let running = if remaining.is_zero() {
                None
            } else {
                tokio::time::timeout(remaining, ffmpeg::is_ffmpeg_running())
                    .await
                    .ok()
            };
            if running.is_none() {
                if let Some(_intent) = take_request(Some(request_id)) {
                    set_status("failed", false, Some("推流正在准备或切换，请稍后重试"));
                }
                return;
            }
            if running == Some(false) {
                if let Some(Intent {
                    candidate,
                    _admission,
                    ..
                }) = take_request(Some(request_id))
                {
                    if !matches!(
                        tokio::time::timeout(
                            deadline.saturating_duration_since(Instant::now()),
                            restart_idle(candidate)
                        )
                        .await,
                        Ok(Ok(()))
                    ) {
                        set_status("failed", false, Some("程序重启失败"));
                    }
                }
                return;
            }
            if Instant::now() >= deadline {
                if let Some(_intent) = take_request(Some(request_id)) {
                    set_status("failed", false, Some("推流正在准备或切换，请稍后重试"));
                }
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    Ok(())
}

fn take_request(expected: Option<u64>) -> Option<Intent> {
    let mut request = REQUEST.lock().unwrap_or_else(|error| error.into_inner());
    if expected.is_some_and(|expected| {
        request
            .as_ref()
            .is_none_or(|intent| intent.request_id != expected)
    }) {
        return None;
    }
    request.take()
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Capsule {
    version: u32,
    main: os::ProcessIdentity,
    executable: PathBuf,
    data_dir: PathBuf,
    lock_fd: RawFd,
    media: Option<handoff::MediaSnapshot>,
    grant: Option<crate::cluster::restart::Grant>,
    history: Option<crate::history::Continuation>,
    relay: Option<relay::Snapshot>,
}
struct Pending {
    capsule: Capsule,
}

pub(super) fn early_entry() -> io::Result<Option<i32>> {
    let argv: Vec<_> = std::env::args_os().collect();
    if argv.get(1).is_some_and(|arg| arg == PROBE_MODE) {
        if cfg!(feature = "tauri-build") {
            return Err(error(io::ErrorKind::Unsupported, "桌面版本不支持保流重启"));
        }
        if argv.len() != 2 {
            return Err(invalid());
        }
        let _ = os::open_pidfd(std::process::id())?;
        let _ = os::seal(&handoff::PROTOCOL_VERSION)?;
        // SAFETY: probe is single threaded and exits immediately; CLONE_FILES
        // merely isolates its descriptor table, without privileges/namespaces.
        if unsafe { libc::unshare(libc::CLONE_FILES) } != 0 {
            return Err(io::Error::last_os_error());
        }
        println!("bilistream-stream-restart:{}", handoff::PROTOCOL_VERSION);
        return Ok(Some(0));
    }
    if argv.get(1).is_some_and(|arg| arg == handoff::GUARDIAN_MODE) {
        if argv.len() != 3 {
            return Err(invalid());
        }
        let fd = argv[2]
            .to_str()
            .and_then(|s| s.parse::<RawFd>().ok())
            .ok_or_else(invalid)?;
        handoff::guardian_entry(fd)?;
        return Ok(Some(0));
    }
    let Some(fd) = std::env::var_os(CAPSULE_ENV) else {
        return Ok(None);
    };
    let fd = fd
        .to_str()
        .and_then(|s| s.parse::<RawFd>().ok())
        .ok_or_else(invalid)?;
    let capsule: Capsule = os::read_sealed(fd)?;
    let main = os::process_identity(std::process::id())?;
    if capsule.version != handoff::PROTOCOL_VERSION
        || main.pid != capsule.main.pid
        || main.start_ticks != capsule.main.start_ticks
        || main.parent != capsule.main.parent
        || main.group != capsule.main.group
        || std::env::current_exe()?.canonicalize()? != capsule.executable.canonicalize()?
    {
        return Err(invalid());
    }
    let mut unique = HashSet::from([fd]);
    if capsule.lock_fd < 3 || !unique.insert(capsule.lock_fd) {
        return Err(invalid());
    }
    if let Some(media) = &capsule.media {
        for inherited in media.inherited_fds() {
            if inherited < 3 || !unique.insert(inherited) {
                return Err(invalid());
            }
        }
    }
    if capsule.media.is_some() != capsule.grant.is_some()
        || capsule.media.is_some() != capsule.relay.is_some()
        || capsule.media.is_none() && capsule.history.is_some()
    {
        return Err(invalid());
    }
    for descriptor in unique {
        os::inheritable(descriptor, false)?;
    }
    // SAFETY: private, immutable handoff names a unique validated role; ownership
    // is consumed once, before any runtime or Store initialization.
    let lock = unsafe { File::from_raw_fd(capsule.lock_fd) };
    crate::storage::install_restart_lock(lock, capsule.data_dir.clone())?;
    // SAFETY: startup is single threaded; remove the consumed one-use channel.
    unsafe {
        std::env::remove_var(CAPSULE_ENV);
    }
    // SAFETY: capsule fd is ours and distinct from every transferred role.
    drop(unsafe { File::from_raw_fd(fd) });
    *PENDING.lock().unwrap_or_else(|error| error.into_inner()) = Some(Pending { capsule });
    set_status("adopting", false, None);
    Ok(None)
}

pub(in crate::runtime) async fn adopt_before_services() -> io::Result<()> {
    let pending = PENDING
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take();
    let Some(Pending { capsule }) = pending else {
        return Ok(());
    };
    let result = adopt_capsule(capsule).await;
    if result.is_err() {
        ffmpeg::fence_ffmpeg().await;
        set_status("failed", false, Some("原推流接管失败"));
    }
    result
}

async fn adopt_capsule(capsule: Capsule) -> io::Result<()> {
    let Some(media) = capsule.media else {
        set_status("resumed", false, None);
        return Ok(());
    };
    let cfg = crate::config::load_config().await.map_err(|_| invalid())?;
    let relay = capsule.relay.ok_or_else(invalid)?;
    relay.validate(&cfg)?;
    let grant = capsule.grant.ok_or_else(invalid)?;
    if cfg.history.enabled != capsule.history.is_some()
        || grant.session() != media.session().id()
        || grant.deadline_monotonic_ns() != media.deadline_ns()
        || capsule.history.as_ref().is_some_and(|history| {
            media.history_identity() != Some((history.seq(), history.run()))
                || history.room() != cfg.bililive.room.max(0) as u64
        })
    {
        return Err(invalid());
    }
    let adopted = handoff::adopt(&media).await?;
    crate::cluster::restart::install(&cfg, &grant, adopted.session().id())?;
    let guard = crate::history::start_with_continuation(capsule.history)
        .await
        .map_err(|_| invalid())?;
    adopted.resume_readers().await?;
    *RESUMED.lock().unwrap_or_else(|error| error.into_inner()) = Some(ResumedRelay {
        relay,
        adopted,
        guard,
    });
    Ok(())
}

pub(in crate::runtime) fn take_pending() -> Option<ResumedRelay> {
    RESUMED
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take()
}

#[cfg(any(test, not(feature = "tauri-build")))]
async fn restart_idle(candidate: PinnedCandidate) -> io::Result<()> {
    let _capture_pause =
        ffmpeg::frame::pause_for_restart(tokio::time::Instant::now() + REQUEST_BUDGET).await?;
    let store = crate::storage::global()?;
    let cfg = crate::config::load_config().await.ok();
    if let Some(cfg) = cfg.as_ref() {
        crate::cluster::handoff::persist(cfg)
            .await
            .map_err(io::Error::other)?;
    }
    let lock = store.export_restart_lock()?;
    let pause_store = store.clone();
    let _pause = tokio::task::spawn_blocking(move || pause_store.pause_for_restart(STORE_BUDGET))
        .await
        .map_err(|_| failed())??;
    let capsule = Capsule {
        version: handoff::PROTOCOL_VERSION,
        main: os::process_identity(std::process::id())?,
        executable: candidate.installed()?,
        data_dir: store.data_dir().canonicalize()?,
        lock_fd: lock.as_raw_fd(),
        media: None,
        grant: None,
        history: None,
        relay: None,
    };
    let image = ExecImage::prepare(candidate, capsule, &[])?;
    let idle = handoff::idle_restart_guard().await?;
    if !idle.valid() {
        return Err(invalid());
    }
    crate::cluster::handoff::at_idle_exec(cfg.as_ref(), || image.execute())
}

fn cstring(value: &OsStr) -> io::Result<CString> {
    CString::new(value.as_bytes()).map_err(|_| invalid())
}

struct ExecImage {
    candidate: PinnedCandidate,
    capsule: File,
    argv: Vec<CString>,
    environment: Vec<CString>,
    inherited: Vec<RawFd>,
    #[cfg(test)]
    after_unshare: Option<Box<dyn FnOnce() + Send>>,
}

impl ExecImage {
    fn prepare(
        candidate: PinnedCandidate,
        capsule: Capsule,
        media_fds: &[RawFd],
    ) -> io::Result<Self> {
        let file = os::seal(&capsule)?;
        let spec = crate::webui::restart::restart_spec().map_err(|_| invalid())?;
        let exe = candidate.installed()?;
        let mut argv = vec![cstring(exe.as_os_str())?];
        argv.extend(
            spec.args
                .iter()
                .map(|s| cstring(OsStr::new(s)))
                .collect::<io::Result<Vec<_>>>()?,
        );
        let mut environment = Vec::new();
        for (name, value) in std::env::vars_os() {
            if name == "BILISTREAM_PASSWORD" || name == CAPSULE_ENV {
                continue;
            }
            let mut joined = name;
            joined.push("=");
            joined.push(value);
            environment.push(cstring(&joined)?);
        }
        environment.push(
            CString::new(format!("{CAPSULE_ENV}={}", file.as_raw_fd())).map_err(|_| invalid())?,
        );
        let mut inherited = media_fds.to_vec();
        inherited.extend([file.as_raw_fd(), capsule.lock_fd]);
        Ok(Self {
            candidate,
            capsule: file,
            argv,
            environment,
            inherited,
            #[cfg(test)]
            after_unshare: None,
        })
    }

    /// Called with the supervisor's final ownership/fence guard held. Joining
    /// synchronously prevents cancellation from releasing ownership mid-exec.
    /// No asynchronous work or application I/O belongs in this boundary.
    fn execute(self) -> io::Result<()> {
        let Self {
            candidate,
            capsule,
            argv,
            environment,
            inherited,
            #[cfg(test)]
            after_unshare,
        } = self;
        let executable_fd = candidate.file.as_raw_fd();
        let result = std::thread::Builder::new()
            .name("bilistream-exec".into())
            .spawn(move || {
                let mut argv_ptrs: Vec<_> = argv.iter().map(|value| value.as_ptr()).collect();
                argv_ptrs.push(std::ptr::null());
                let mut env_ptrs: Vec<_> = environment.iter().map(|value| value.as_ptr()).collect();
                env_ptrs.push(std::ptr::null());
                // Give only this short-lived thread a private descriptor table.
                // Other threads can fork safely: their originals remain CLOEXEC.
                // On exec error, thread exit closes this duplicate table and the
                // original application's FD flags and owners remain untouched.
                // SAFETY: Linux unshare(CLONE_FILES) copies this thread's fd table.
                if unsafe { libc::unshare(libc::CLONE_FILES) } != 0 {
                    return Err(io::Error::last_os_error());
                }
                for fd in inherited {
                    os::inheritable(fd, true)?;
                }
                #[cfg(test)]
                if let Some(after_unshare) = after_unshare {
                    after_unshare();
                }
                // SAFETY: arrays are nul-terminated and their CStrings remain alive;
                // executable_fd pins the probed installed inode. No Rust is run in
                // a forked child; successful exec replaces the original process.
                unsafe {
                    libc::syscall(
                        libc::SYS_execveat,
                        executable_fd,
                        c"".as_ptr(),
                        argv_ptrs.as_ptr(),
                        env_ptrs.as_ptr(),
                        libc::AT_EMPTY_PATH,
                    );
                }
                Err(io::Error::last_os_error())
            })?
            .join()
            .map_err(|_| failed())?;
        // These owners stay in the original FD table. Dropping them inside the
        // unshared thread would leak their original-table descriptors on error.
        drop(capsule);
        drop(candidate);
        result
    }
}

pub(in crate::runtime) use relay::wait_for_push_exit;

#[cfg(test)]
mod tests;
