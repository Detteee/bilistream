//! Linux same-PID media handoff. The real session stays registered throughout:
//! stop/fence always acts on the same children, including before reader resume.

pub(super) mod guardian;
pub(crate) mod linux;
pub(super) mod reader;

use super::*;
use serde::{Deserialize, Serialize};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

pub(crate) const PROTOCOL_VERSION: u32 = 2;
pub(crate) const GUARDIAN_MODE: &str = guardian::MODE;

pub(crate) fn guardian_entry(fd: RawFd) -> io::Result<()> {
    guardian::run(fd)
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Identity {
    node: String,
    platform: String,
    channel: String,
    source: BroadcastSource,
    history: Option<(u64, u64)>,
    diagnostic: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ChildSnapshot {
    process: linux::ProcessIdentity,
    role: ChildRole,
    started_ns: u64,
    stderr_fd: RawFd,
    level: String,
}

/// Private bounded data carried only in the sealed restart descriptor. It is
/// deliberately not Debug: future private source fields must never be logged.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MediaSnapshot {
    version: u32,
    parent: linux::ProcessIdentity,
    session: FfmpegSession,
    generation: u64,
    deadline_ns: u64,
    identity: Identity,
    children: Vec<ChildSnapshot>,
    cache_dir: Option<PathBuf>,
    capture: frame::Launch,
    stats: Stats,
    warnings: crate::plugins::danmaku::warning::WarningHandoff,
    guardian: Option<guardian::Ticket>,
}

impl MediaSnapshot {
    pub(crate) fn session(&self) -> FfmpegSession {
        self.session
    }
    pub(crate) fn history_identity(&self) -> Option<(u64, u64)> {
        self.identity.history
    }
    pub(crate) fn deadline_ns(&self) -> u64 {
        self.deadline_ns
    }
    pub(crate) fn inherited_fds(&self) -> Vec<RawFd> {
        self.children
            .iter()
            .map(|child| child.stderr_fd)
            .chain(self.guardian.iter().map(|guard| guard.control_fd))
            .collect()
    }
}

pub(crate) struct PreparedMedia {
    snapshot: MediaSnapshot,
    released: bool,
    _capture_pause: frame::RestartPause,
}

impl PreparedMedia {
    pub(crate) fn snapshot(&self) -> MediaSnapshot {
        self.snapshot.clone()
    }

    pub(crate) async fn arm_guardian(&mut self) -> io::Result<()> {
        if self.snapshot.guardian.is_some() {
            return Err(invalid());
        }
        let children = self
            .snapshot
            .children
            .iter()
            .map(|child| (child.process, matches!(child.role, ChildRole::Ingest)))
            .collect::<Vec<_>>();
        let fds = self
            .snapshot
            .children
            .iter()
            .map(|child| child.stderr_fd)
            .collect::<Vec<_>>();
        FFMPEG_SUPERVISOR
            .interruptible(async {
                let mut registry = FFMPEG_SUPERVISOR.lock().await;
                let process =
                    matching_process(&mut registry, self.snapshot.session).ok_or_else(invalid)?;
                if stop_restart_generation() != self.snapshot.generation {
                    return Err(invalid());
                }
                process.restart_guardian = Some(guardian::Guardian::spawn(
                    self.snapshot.deadline_ns,
                    &children,
                    &fds,
                )?);
                let guardian = process.restart_guardian.as_mut().ok_or_else(invalid)?;
                if let Err(error) = guardian.await_armed().await {
                    guardian.finish_stopped().await;
                    process.restart_guardian = None;
                    return Err(error);
                }
                self.snapshot.guardian = Some(guardian.ticket());
                Ok(())
            })
            .await
            .ok_or_else(invalid)??;
        Ok(())
    }

    /// Called only at the actual exec syscall boundary. No ownership is dropped
    /// on successful exec; if it returns, caller must invoke rollback().
    pub(crate) fn inherited_fds(&self) -> Vec<RawFd> {
        self.snapshot.inherited_fds()
    }

    /// Held only across the final descriptor operations and exec syscall.
    /// It keeps the exact registry/FD ownership alive and serializes the fence
    /// admission watch; callers must not await or do application I/O while held.
    pub(crate) async fn exec_guard(&self) -> io::Result<MediaExecGuard> {
        let mut registry = FFMPEG_SUPERVISOR.lock().await;
        let process = matching_process(&mut registry, self.snapshot.session).ok_or_else(invalid)?;
        let guardian = process.restart_guardian.as_ref().ok_or_else(invalid)?;
        if guardian.ticket().control_fd
            != self
                .snapshot
                .guardian
                .as_ref()
                .ok_or_else(invalid)?
                .control_fd
            || stop_restart_generation() != self.snapshot.generation
            || linux::monotonic_ns()? >= self.snapshot.deadline_ns
        {
            return Err(invalid());
        }
        for child in &self.snapshot.children {
            let pidfd = linux::open_pidfd(child.process.pid)?;
            let identity = linux::process_identity(child.process.pid)?;
            if identity.start_ticks != child.process.start_ticks
                || identity.parent != std::process::id()
                || !linux::pidfd_alive(&pidfd)?
            {
                return Err(invalid());
            }
        }
        let fencing = FFMPEG_SUPERVISOR.fencing.borrow();
        if *fencing {
            return Err(invalid());
        }
        Ok(MediaExecGuard {
            _registry: registry,
            _fencing: fencing,
            generation: self.snapshot.generation,
            deadline_ns: self.snapshot.deadline_ns,
            warnings: self.snapshot.warnings.clone(),
        })
    }

    pub(crate) async fn rollback(mut self) -> io::Result<()> {
        let result = rollback_existing(&self.snapshot).await;
        self.released = true;
        result
    }
}

impl Drop for PreparedMedia {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        let snapshot = self.snapshot.clone();
        // Cancellation must not leave ordinary readers paused. If a guardian
        // already owns the interval, the same ordered handback is used.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                if rollback_existing(&snapshot).await.is_err() {
                    stop_ffmpeg_session(snapshot.session).await;
                }
            });
        }
    }
}

pub(crate) async fn prepare(session: FfmpegSession, deadline_ns: u64) -> io::Result<PreparedMedia> {
    let now = linux::monotonic_ns()?;
    if deadline_ns.saturating_sub(now) < 200_000_000 {
        return Err(expired());
    }
    // Close optional sampling before taking media locks. Its owner must reap
    // helpers and close private files; successful exec runs no old destructors.
    let capture_pause = frame::pause_for_restart(
        tokio::time::Instant::now() + Duration::from_nanos(deadline_ns - now),
    )
    .await?;
    FFMPEG_SUPERVISOR
        .interruptible(async {
            let mut registry = FFMPEG_SUPERVISOR.lock().await;
            let process = matching_process(&mut registry, session).ok_or_else(invalid)?;
            let refusal = if process.restart_guardian.is_some() {
                Some("原推流仍在交接，暂不能再次保流重启")
            } else if process.tasks.0.is_empty() {
                Some("推流监测任务尚未就绪，暂不能保流重启")
            } else if MANUAL_STOP.load(Ordering::Relaxed) {
                Some("存在尚未处理的停止推流请求，暂不能保流重启")
            } else if MANUAL_RESTART.load(Ordering::Relaxed) {
                Some("存在尚未处理的重启推流请求，暂不能保流重启")
            } else if !FFMPEG_PUSH_ACTIVE.load(Ordering::Relaxed)
                || LAST_PUSH_PROGRESS_TIME.load(Ordering::Relaxed) == 0
            {
                Some("尚未观察到实际推流输出，暂不能保流重启")
            } else if get_ffmpeg_speed().is_none_or(|speed| speed <= 0.0) {
                Some("当前推流速度不可用或未前进，暂不能保流重启")
            } else if check_ffmpeg_stuck(STARTUP_NO_STATS_TIMEOUT_SECS).is_some() {
                Some("推流进度检查未通过，暂不能保流重启")
            } else {
                None
            };
            if let Some(reason) = refusal {
                return Err(io::Error::new(io::ErrorKind::WouldBlock, reason));
            }
            let warnings = process.log.identity.warnings.prepare_handoff()?;
            let mut children = Vec::new();
            for (child, log) in process
                .children
                .iter()
                .map(|child| (&child.child, &child.log))
                .chain(process.ingest.iter().map(|ingest| (&ingest.0, &ingest.1)))
            {
                let pid = child.id().ok_or_else(invalid)?;
                let identity = linux::process_identity(pid)?;
                if identity.parent != std::process::id() {
                    return Err(invalid());
                }
                let pidfd = linux::open_pidfd(pid)?;
                if !linux::pidfd_alive(&pidfd)? {
                    return Err(invalid());
                }
                let reader = process
                    .tasks
                    .1
                    .iter()
                    .find(|reader| reader.log.pid == Some(pid))
                    .ok_or_else(invalid)?;
                children.push(ChildSnapshot {
                    process: identity,
                    role: log.role,
                    started_ns: now.saturating_sub(
                        log.started.elapsed().as_nanos().min(u64::MAX as u128) as u64,
                    ),
                    stderr_fd: reader.fd.as_raw_fd(),
                    level: reader.level.clone(),
                });
            }
            if children.is_empty()
                || children.len() > 3
                || children.len() != process.tasks.1.len()
                || children
                    .iter()
                    .filter(|child| matches!(child.role, ChildRole::Ffmpeg(FfmpegStatsRole::Push)))
                    .count()
                    != 1
            {
                return Err(invalid());
            }
            let (history, diagnostic) = if let Some(history) = &process.log.identity.history {
                let history = history.0.lock().unwrap_or_else(|error| error.into_inner());
                if history.stuck.is_some() {
                    return Err(invalid());
                }
                (history.identity, history.diagnostic.clone())
            } else {
                (None, None)
            };
            let identity = Identity {
                node: process.log.identity.node.clone(),
                platform: process.log.identity.platform.clone(),
                channel: process.log.identity.channel.clone(),
                source: process.log.identity.source.clone(),
                history,
                diagnostic,
            };
            let snapshot = MediaSnapshot {
                version: PROTOCOL_VERSION,
                parent: linux::process_identity(std::process::id())?,
                session,
                generation: stop_restart_generation(),
                deadline_ns,
                identity,
                children,
                cache_dir: process.cache_dir.clone(),
                capture: process.capture,
                stats: Stats::capture(),
                warnings,
                guardian: None,
            };
            let mut prepared = PreparedMedia {
                snapshot,
                released: false,
                _capture_pause: capture_pause,
            };
            for task in &process.tasks.0 {
                task.abort();
            }
            // Join cancelled readers before allowing another process to consume
            // their pipe; merely dropping JoinHandles would not guarantee this.
            for task in process.tasks.0.drain(..) {
                let _ = task.await;
            }
            prepared.snapshot.stats = Stats::capture();
            Ok(prepared)
        })
        .await
        .ok_or_else(invalid)?
}

pub(crate) struct MediaExecGuard {
    _registry: MutexGuard<'static, Option<FfmpegProcess>>,
    _fencing: tokio::sync::watch::Ref<'static, bool>,
    generation: u64,
    deadline_ns: u64,
    warnings: crate::plugins::danmaku::warning::WarningHandoff,
}

impl MediaExecGuard {
    pub(crate) fn valid(&self) -> bool {
        !*self._fencing
            && stop_restart_generation() == self.generation
            && linux::monotonic_ns().is_ok_and(|now| now < self.deadline_ns)
    }

    /// The closure may only perform final descriptor setup and synchronous
    /// exec/thread join. Warning callbacks cannot commit a newer hold in this
    /// window, and a change made during asynchronous preparation refuses exec.
    pub(crate) fn run<T>(&self, execute: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        let process = self._registry.as_ref().ok_or_else(invalid)?;
        process
            .log
            .identity
            .warnings
            .at_handoff(&self.warnings, || {
                if !self.valid() {
                    return Err(invalid());
                }
                execute()
            })
    }
}

pub(crate) struct AdoptedMedia {
    session: FfmpegSession,
    generation: u64,
    deadline_ns: u64,
    baseline_sequence: u64,
    baseline_frame: u64,
    baseline_time: u32,
}

/// Register real owned children before starting any control API or watchdog.
pub(crate) async fn adopt(snapshot: &MediaSnapshot) -> io::Result<AdoptedMedia> {
    let now = linux::monotonic_ns()?;
    let main = linux::process_identity(std::process::id())?;
    if snapshot.version != PROTOCOL_VERSION
        || main.pid != snapshot.parent.pid
        || main.start_ticks != snapshot.parent.start_ticks
        || now >= snapshot.deadline_ns
        || snapshot.children.is_empty()
        || snapshot.children.len() > 3
        || snapshot.session.run == 0
        || snapshot.session.run == u64::MAX
    {
        return Err(invalid());
    }
    let ticket = snapshot.guardian.as_ref().ok_or_else(invalid)?;
    if ticket.deadline_ns != snapshot.deadline_ns {
        return Err(invalid());
    }
    let mut unique = std::collections::HashSet::new();
    for fd in snapshot.inherited_fds() {
        if fd < 3 || !unique.insert(fd) {
            return Err(invalid());
        }
    }
    let mut registry = FFMPEG_SUPERVISOR.lock().await;
    if registry.is_some() {
        return Err(invalid());
    }
    let warnings = warning_tracker();
    warnings.restore_handoff(&snapshot.warnings)?;
    let history = snapshot.identity.history.map(|identity| {
        let history = FfmpegRunHistory::default();
        {
            let mut data = history.0.lock().unwrap_or_else(|error| error.into_inner());
            data.identity = Some(identity);
            data.diagnostic = snapshot.identity.diagnostic.clone();
        }
        history
    });
    let identity = FfmpegStreamIdentity {
        node: snapshot.identity.node.clone(),
        platform: snapshot.identity.platform.clone(),
        channel: snapshot.identity.channel.clone(),
        history,
        source: snapshot.identity.source.clone(),
        warnings,
    };
    let context = SessionLogContext::new(identity, snapshot.session);
    let mut process = FfmpegProcess {
        session: snapshot.session,
        log: context.clone(),
        tasks: SessionTasks::default(),
        children: Vec::new(),
        ingest: None,
        pid: None,
        cache_dir: snapshot.cache_dir.clone(),
        capture: snapshot.capture,
        _warning_owner: Some(context.own_source()),
        restart_guardian: Some(guardian::Guardian::adopt(ticket)?),
    };
    let adopted = (|| -> io::Result<()> {
        for child in &snapshot.children {
            linux::validate_pipe(child.stderr_fd)?;
            linux::inheritable(child.stderr_fd, false)?;
            let owned = ManagedChild::inherit(child.process.pid, child.process.start_ticks)?;
            let started = Instant::now()
                .checked_sub(Duration::from_nanos(now.saturating_sub(child.started_ns)))
                .ok_or_else(invalid)?;
            let log = ChildLogContext {
                session: context.clone(),
                role: child.role,
                pid: Some(child.process.pid),
                started,
                exit_logged: Arc::new(AtomicBool::new(false)),
            };
            // SAFETY: the sealed descriptor uniquely names this verified inherited
            // read end; the loop consumes each number only once.
            let fd = unsafe { OwnedFd::from_raw_fd(child.stderr_fd) };
            process.tasks.1.push(reader::Reader {
                fd,
                log: log.clone(),
                level: child.level.clone(),
            });
            match child.role {
                ChildRole::Ingest => {
                    if process.ingest.is_some() || child.process.group != child.process.pid {
                        return Err(invalid());
                    }
                    process.ingest = Some(IngestProcess(owned, log));
                }
                ChildRole::Ffmpeg(_) => {
                    if process.pid.is_none() {
                        process.pid = Some(child.process.pid);
                    }
                    process.children.push(FfmpegChild { child: owned, log });
                }
            }
        }
        if process
            .children
            .iter()
            .filter(|child| matches!(child.log.role, ChildRole::Ffmpeg(FfmpegStatsRole::Push)))
            .count()
            != 1
        {
            return Err(invalid());
        }
        Ok(())
    })();
    if let Err(error) = adopted {
        // A failed partial adoption must include children not reconstructed
        // yet. Signal the full verified inventory before stopping guardian or
        // allowing any locally constructed handle to reap an ingest leader.
        fence_snapshot(snapshot);
        let _ = process.kill().await;
        return Err(error);
    }
    snapshot.stats.restore();
    STOP_RESTART_GENERATION.store(snapshot.generation, Ordering::Release);
    NEXT_SESSION.fetch_max(snapshot.session.run + 1, Ordering::Relaxed);
    SOURCE_ORDINALS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .entry(source_key(&context.identity))
        .and_modify(|value| *value = (*value).max(snapshot.session.ordinal))
        .or_insert(snapshot.session.ordinal);
    let result = AdoptedMedia {
        session: snapshot.session,
        generation: snapshot.generation,
        deadline_ns: snapshot.deadline_ns,
        baseline_sequence: PUSH_STATS_SEQUENCE.load(Ordering::Relaxed),
        baseline_frame: FFMPEG_PUSH_FRAME.load(Ordering::Relaxed),
        baseline_time: LAST_STREAM_TIME.load(Ordering::Relaxed),
    };
    *registry = Some(process);
    Ok(result)
}

fn fence_snapshot(snapshot: &MediaSnapshot) {
    let owned: Vec<_> = snapshot
        .children
        .iter()
        .filter_map(|child| {
            let pidfd = linux::open_pidfd(child.process.pid).ok()?;
            let actual = linux::process_identity(child.process.pid).ok()?;
            (actual.start_ticks == child.process.start_ticks && actual.parent == std::process::id())
                .then_some((child, pidfd, actual))
        })
        .collect();
    for (child, _, actual) in &owned {
        if matches!(child.role, ChildRole::Ingest) && actual.group == actual.pid {
            // SAFETY: the captured unreaped original leader still owns this group.
            unsafe {
                libc::kill(-(actual.pid as i32), libc::SIGKILL);
            }
        }
    }
    for (_, pidfd, _) in owned {
        let _ = linux::signal_pidfd(&pidfd, libc::SIGKILL);
    }
}

impl AdoptedMedia {
    pub(crate) fn session(&self) -> FfmpegSession {
        self.session
    }

    pub(crate) fn deadline_ns(&self) -> u64 {
        self.deadline_ns
    }

    pub(crate) async fn resume_readers(&self) -> io::Result<()> {
        resume_existing(self.session, self.generation).await
    }

    pub(crate) async fn await_progress(&self) -> io::Result<()> {
        loop {
            if linux::monotonic_ns()? >= self.deadline_ns {
                return Err(expired());
            }
            if current_ffmpeg_session().await != Some(self.session)
                || stop_restart_generation() != self.generation
            {
                return Err(invalid());
            }
            let fresh = PUSH_STATS_SEQUENCE.load(Ordering::Acquire) > self.baseline_sequence;
            let frame = FFMPEG_PUSH_FRAME.load(Ordering::Relaxed);
            let advanced = LAST_STREAM_TIME.load(Ordering::Relaxed) > self.baseline_time
                || self.baseline_frame != OPTIONAL_U64_NONE
                    && frame != OPTIONAL_U64_NONE
                    && frame > self.baseline_frame;
            let moving = get_ffmpeg_speed().is_some_and(|speed| speed > 0.0)
                && f32_from_atomic_bits(&FFMPEG_BITRATE_KBPS).is_some_and(|rate| rate > 0.0);
            if fresh && advanced && moving {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Caller has restored runtime/history and obtained fresh cluster permission.
    /// This final step requires real post-handoff progress, installs media timeout
    /// monitoring, then obtains guardian's deadline-ordered disarm confirmation.
    pub(crate) async fn complete(self) -> io::Result<()> {
        self.await_progress().await?;
        FFMPEG_SUPERVISOR
            .interruptible(async {
                let mut registry = FFMPEG_SUPERVISOR.lock().await;
                let process = matching_process(&mut registry, self.session).ok_or_else(invalid)?;
                if stop_restart_generation() != self.generation {
                    return Err(invalid());
                }
                process.tasks.0.push(start_ffmpeg_timeout_monitor(
                    self.session,
                    STARTUP_NO_STATS_TIMEOUT_SECS,
                ));
                if let Some(guardian) = process.restart_guardian.as_mut() {
                    guardian.disarm().await?;
                }
                process.restart_guardian = None;
                Ok(())
            })
            .await
            .ok_or_else(invalid)?
    }
}

async fn rollback_existing(snapshot: &MediaSnapshot) -> io::Result<()> {
    let resumed = AdoptedMedia {
        session: snapshot.session,
        generation: snapshot.generation,
        deadline_ns: snapshot.deadline_ns,
        baseline_sequence: PUSH_STATS_SEQUENCE.load(Ordering::Acquire),
        baseline_frame: FFMPEG_PUSH_FRAME.load(Ordering::Relaxed),
        baseline_time: LAST_STREAM_TIME.load(Ordering::Relaxed),
    };
    resumed.resume_readers().await?;
    resumed.complete().await
}

async fn resume_existing(session: FfmpegSession, generation: u64) -> io::Result<()> {
    FFMPEG_SUPERVISOR
        .interruptible(async {
            let mut registry = FFMPEG_SUPERVISOR.lock().await;
            let process = matching_process(&mut registry, session).ok_or_else(invalid)?;
            if stop_restart_generation() != generation {
                return Err(invalid());
            }
            if let Some(guardian) = process.restart_guardian.as_mut() {
                guardian.pause_readers().await?;
            }
            if !process.tasks.0.is_empty() {
                return Err(invalid());
            }
            for reader in &process.tasks.1 {
                process.tasks.0.push(reader.start()?);
            }
            if let Some(cache) = process.cache_dir.clone() {
                process
                    .tasks
                    .0
                    .push(start_hls_cache_byte_monitor_inner(session, cache, true));
            }
            Ok(())
        })
        .await
        .ok_or_else(invalid)?
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stats {
    words: [u32; 14],
    counters: [u64; 5],
    cached: bool,
    active: bool,
}

fn stat_words() -> [&'static AtomicU32; 14] {
    [
        &FFMPEG_SPEED,
        &FFMPEG_CACHE_SPEED,
        &FFMPEG_BITRATE_KBPS,
        &FFMPEG_CACHE_BITRATE_KBPS,
        &FFMPEG_PUSH_FPS,
        &FFMPEG_PUSH_STARTED_AT,
        &LAST_PROGRESS_TIME,
        &LAST_PUSH_PROGRESS_TIME,
        &LAST_CACHE_PROGRESS_TIME,
        &LAST_STREAM_TIME,
        &FFMPEG_CACHE_TIME_SECS,
        &LAST_STREAM_TIME_UPDATE,
        &LOW_SPEED_SINCE,
        &NETWORK_IDLE_SINCE,
    ]
}
fn stat_counters() -> [&'static AtomicU64; 5] {
    [
        &FFMPEG_TOTAL_BYTES,
        &FFMPEG_CACHE_TOTAL_BYTES,
        &FFMPEG_PUSH_FRAME,
        &FFMPEG_LAST_SAMPLE_MS,
        &FFMPEG_CACHE_LAST_SAMPLE_MS,
    ]
}
impl Stats {
    fn capture() -> Self {
        Self {
            words: stat_words().map(|cell| cell.load(Ordering::Relaxed)),
            counters: stat_counters().map(|cell| cell.load(Ordering::Relaxed)),
            cached: FFMPEG_HLS_CACHE_ACTIVE.load(Ordering::Relaxed),
            active: FFMPEG_PUSH_ACTIVE.load(Ordering::Relaxed),
        }
    }
    fn restore(&self) {
        for (cell, value) in stat_words().into_iter().zip(self.words) {
            cell.store(value, Ordering::Relaxed);
        }
        for (cell, value) in stat_counters().into_iter().zip(self.counters) {
            cell.store(value, Ordering::Relaxed);
        }
        FFMPEG_HLS_CACHE_ACTIVE.store(self.cached, Ordering::Relaxed);
        FFMPEG_PUSH_ACTIVE.store(self.active, Ordering::Relaxed);
    }
}
fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "推流交接状态不匹配")
}
fn expired() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "保流交接期限已到")
}

/// Excludes a media spawn while an idle application performs its final exec.
/// This holds the existing supervisor lock rather than inventing another gate.
#[cfg(any(test, not(feature = "tauri-build")))]
pub(crate) struct IdleRestartGuard {
    _registry: MutexGuard<'static, Option<FfmpegProcess>>,
    fencing: tokio::sync::watch::Ref<'static, bool>,
}

#[cfg(any(test, not(feature = "tauri-build")))]
impl IdleRestartGuard {
    pub(crate) fn valid(&self) -> bool {
        !*self.fencing
    }
}

#[cfg(any(test, not(feature = "tauri-build")))]
pub(crate) async fn idle_restart_guard() -> io::Result<IdleRestartGuard> {
    let registry = FFMPEG_SUPERVISOR.lock().await;
    let fencing = FFMPEG_SUPERVISOR.fencing.borrow();
    if registry.is_some() || *fencing {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "推流状态已改变，请重试",
        ));
    }
    Ok(IdleRestartGuard {
        _registry: registry,
        fencing,
    })
}

#[cfg(test)]
pub(crate) mod tests;

pub(crate) async fn current_run_history(session: FfmpegSession) -> Option<FfmpegRunHistory> {
    let mut registry = FFMPEG_SUPERVISOR.lock().await;
    matching_process(&mut registry, session)?
        .log
        .identity
        .history
        .clone()
}
