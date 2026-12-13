mod child;
pub(crate) mod frame;
#[cfg(target_os = "linux")]
pub(crate) mod handoff;

use child::ManagedChild;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::future::Future;
use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tokio::process::{Child, Command};
use tokio::sync::{watch, Mutex, MutexGuard};
use tokio::task::JoinHandle;

use super::danmaku::warning::{
    warning_tracker, BroadcastSource, PushWarningRelease, SourceOwner, WarningRelease,
    WarningTracker,
};
use super::subprocess::{configure_tokio_no_window, executable_command};
use crate::logging::{
    exit_status, has_sensitive_data, human_duration, safe_diagnostic, safe_diagnostic_continuation,
    safe_text,
};

// Stuck-detection thresholds for live HLS restreaming.
const LOW_SPEED_THRESHOLD: f32 = 0.98;
const LOW_SPEED_TIMEOUT_SECS: u32 = 60;
const STREAM_TIME_FROZEN_SECS: u32 = 10;
const STARTUP_NO_STATS_TIMEOUT_SECS: u64 = 30;
const CACHE_PLAYLIST_WAIT_SECS: u64 = 30;
// When a source ends, ffmpeg may keep printing stats with a slowly decaying speed
// while TX/RX stay at zero. Treat sustained zero transfer as drain-complete.
const NETWORK_IDLE_BITRATE_KBPS: f32 = 1.0;
// Match STREAM_TIME_FROZEN_SECS: pre-bfcccde HLS cache mode used stream-time
// freeze for fast end-of-stream shutdown; bfcccde disabled it entirely.
const IDLE_DRAIN_TIMEOUT_SECS: u32 = STREAM_TIME_FROZEN_SECS;

const HLS_CACHE_SEGMENT_SECS: u32 = 2;
const HLS_CACHE_LIST_SIZE: u32 = 30;

#[derive(Clone, Copy)]
pub struct FfmpegCacheOptions {
    pub enabled: bool,
    pub latency_secs: u64,
}

impl FfmpegCacheOptions {
    fn latency_secs(&self) -> u64 {
        self.latency_secs.clamp(1, 60)
    }
}

/// Everything the caller asks for when starting a push.
///
/// Grouped instead of eight positional parameters: `rtmp_url`, `rtmp_key`,
/// `log_level` and `proxy` are all strings, so swapping two of them is a mistake
/// the compiler cannot catch — the same reason `SourceStatus` became a struct.
pub struct FfmpegRequest {
    pub rtmp_url: String,
    pub rtmp_key: String,
    pub source: FfmpegSource,
    pub proxy: Option<String>,
    pub log_level: String,
    pub crop: Option<(u32, u32, u32, u32)>,
    pub cache: FfmpegCacheOptions,
    pub identity: FfmpegStreamIdentity,
    /// Non-secret Bilibili destination captured with this publisher launch.
    pub room_id: u64,
}

/// What a spawn needs once the supervisor lock is held: the destination key the
/// HLS cache path keys its directory on, plus how to run ffmpeg.
struct SpawnRequest {
    rtmp_url_key: String,
    source: FfmpegSource,
    proxy: Option<String>,
    log_level: String,
    crop: Option<(u32, u32, u32, u32)>,
    identity: FfmpegStreamIdentity,
    room_id: u64,
}

/// Pre-muxed MPEG-TS producer (streamlink nicolive) piped into ffmpeg.
#[derive(Clone)]
pub struct PipedIngest {
    pub program: String,
    pub args: Vec<String>,
}

#[derive(Clone)]
pub enum FfmpegSource {
    HlsUrl(String),
    Piped(PipedIngest),
}

fn cache_startup_timeout_secs(latency_secs: u64) -> u64 {
    latency_secs + CACHE_PLAYLIST_WAIT_SECS
}

#[derive(Debug)]
enum StuckReason {
    NoStats {
        elapsed_secs: u32,
        source: &'static str,
    },
    StreamTimeFrozen {
        elapsed_secs: u32,
    },
    LowSpeed {
        elapsed_secs: u32,
    },
    IdleDrain {
        elapsed_secs: u32,
    },
}

impl StuckReason {
    fn history_reason(&self) -> Option<&'static str> {
        match self {
            Self::NoStats { .. } => Some("no_stats"),
            Self::StreamTimeFrozen { .. } => Some("stream_time_frozen"),
            Self::LowSpeed { .. } => Some("low_speed"),
            // An exhausted source draining normally is not a stuck run.
            Self::IdleDrain { .. } => None,
        }
    }
}

// Global process supervisor
lazy_static::lazy_static! {
    static ref FFMPEG_SUPERVISOR: Arc<ProcessSupervisor> = Arc::new(ProcessSupervisor::default());
    // Use atomic for lock-free speed updates (stored as f32 bits)
    static ref FFMPEG_SPEED: Arc<AtomicU32> = Arc::new(AtomicU32::new(0));
    static ref FFMPEG_CACHE_SPEED: Arc<AtomicU32> = Arc::new(AtomicU32::new(0));
    static ref FFMPEG_BITRATE_KBPS: Arc<AtomicU32> = Arc::new(AtomicU32::new(0));
    static ref FFMPEG_CACHE_BITRATE_KBPS: Arc<AtomicU32> = Arc::new(AtomicU32::new(0));
    static ref FFMPEG_PUSH_FPS: Arc<AtomicU32> =
        Arc::new(AtomicU32::new(OPTIONAL_F32_NONE_BITS));
    static ref FFMPEG_TOTAL_BYTES: Arc<AtomicU64> = Arc::new(AtomicU64::new(0));
    static ref FFMPEG_CACHE_TOTAL_BYTES: Arc<AtomicU64> = Arc::new(AtomicU64::new(0));
    static ref FFMPEG_PUSH_FRAME: Arc<AtomicU64> = Arc::new(AtomicU64::new(OPTIONAL_U64_NONE));
    static ref FFMPEG_LAST_SAMPLE_MS: Arc<AtomicU64> = Arc::new(AtomicU64::new(0));
    static ref FFMPEG_CACHE_LAST_SAMPLE_MS: Arc<AtomicU64> = Arc::new(AtomicU64::new(0));
    static ref FFMPEG_HLS_CACHE_ACTIVE: AtomicBool = AtomicBool::new(false);
    // Track last progress time for timeout detection (stored as Unix timestamp in seconds)
    static ref LAST_PROGRESS_TIME: Arc<AtomicU32> = Arc::new(AtomicU32::new(0));
    static ref LAST_PUSH_PROGRESS_TIME: Arc<AtomicU32> = Arc::new(AtomicU32::new(0));
    static ref LAST_CACHE_PROGRESS_TIME: Arc<AtomicU32> = Arc::new(AtomicU32::new(0));
    static ref FFMPEG_PUSH_ACTIVE: AtomicBool = AtomicBool::new(false);
    static ref FFMPEG_PUSH_STARTED_AT: Arc<AtomicU32> = Arc::new(AtomicU32::new(0));
    // Track last reported stream time from ffmpeg (stored as seconds, converted from HH:MM:SS.ms)
    static ref LAST_STREAM_TIME: Arc<AtomicU32> = Arc::new(AtomicU32::new(0));
    static ref FFMPEG_CACHE_TIME_SECS: Arc<AtomicU32> = Arc::new(AtomicU32::new(0));
    // Track when stream time last changed (Unix timestamp in seconds)
    static ref LAST_STREAM_TIME_UPDATE: Arc<AtomicU32> = Arc::new(AtomicU32::new(0));
    // Track when speed first dropped below LOW_SPEED_THRESHOLD (0 = speed is OK)
    static ref LOW_SPEED_SINCE: Arc<AtomicU32> = Arc::new(AtomicU32::new(0));
    // Track when network transfer dropped to idle (0 = transfer active)
    static ref NETWORK_IDLE_SINCE: Arc<AtomicU32> = Arc::new(AtomicU32::new(0));
    static ref FFMPEG_STATS_DISPLAY: Arc<StdMutex<FfmpegStatsDisplay>> =
        Arc::new(StdMutex::new(FfmpegStatsDisplay::default()));
}

// Track if ffmpeg was stopped manually (e.g., via restart button)
static MANUAL_STOP: AtomicBool = AtomicBool::new(false);

// Track if a manual restart was requested (force immediate restart even if stream is live)
static MANUAL_RESTART: AtomicBool = AtomicBool::new(false);

// Bumped by every stop or restart request (each `MANUAL_STOP` or
// `MANUAL_RESTART` set). Unlike the flags it is never cleared, so a consumer
// can tell a request made during its session from one left over from before.
static STOP_RESTART_GENERATION: AtomicU64 = AtomicU64::new(0);

static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);
#[cfg(target_os = "linux")]
static PUSH_STATS_SEQUENCE: AtomicU64 = AtomicU64::new(0);
/// Per-channel session counters: key `(platform, bounded channel)`, value is
/// how many sessions this process has spawned for that channel.
static SOURCE_ORDINALS: std::sync::LazyLock<std::sync::Mutex<HashMap<(String, String), u64>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

/// Bound the ordinal map so a node relaying many channels over a long uptime
/// cannot grow it forever.
const MAX_SOURCE_ORDINALS: usize = 256;

fn next_session(identity: &FfmpegStreamIdentity) -> FfmpegSession {
    let run = NEXT_SESSION.fetch_add(1, Ordering::Relaxed);
    let ordinal = {
        let mut counts = SOURCE_ORDINALS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let key = source_key(identity);
        if counts.len() >= MAX_SOURCE_ORDINALS && !counts.contains_key(&key) {
            if let Some(oldest) = counts
                .iter()
                .min_by_key(|(_, ordinal)| **ordinal)
                .map(|(key, _)| key.clone())
            {
                counts.remove(&oldest);
            }
        }
        let slot = counts.entry(key).or_insert(0);
        *slot += 1;
        *slot
    };
    FfmpegSession { run, ordinal }
}

fn source_key(identity: &FfmpegStreamIdentity) -> (String, String) {
    (
        safe_text(&identity.platform, 8),
        safe_text(&identity.channel, 64),
    )
}

/// One managed relay session: `run` is the per-process spawn sequence
/// (history `runs.run`), `ordinal` counts sessions of the same channel
/// within this process and labels records as `频道_2`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FfmpegSession {
    pub(crate) run: u64,
    pub(crate) ordinal: u64,
}

impl FfmpegSession {
    /// Per-process run id (history `runs.run`).
    pub fn id(self) -> u64 {
        self.run
    }
}

impl fmt::Display for FfmpegSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.ordinal.fmt(f)
    }
}

/// Facts stay with a single child group even after the supervisor removes it.
/// Runtime attaches its relay identity after a successful spawn and reads the
/// diagnostic after wait; neither operation needs another supervisor await.
#[derive(Clone, Default)]
pub struct FfmpegRunHistory(Arc<StdMutex<RunHistory>>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FfmpegStopReason {
    IdleDrain,
    Stalled,
    StartupFailed,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FfmpegRunExit {
    pub(crate) status: Option<std::process::ExitStatus>,
    pub(crate) stop_reason: Option<FfmpegStopReason>,
    pub(crate) terminated_by_supervisor: bool,
}

#[derive(Default)]
struct RunHistory {
    identity: Option<(u64, u64)>,
    diagnostic: Option<String>,
    stuck: Option<(u64, &'static str)>,
    stuck_emitted: bool,
    exit: FfmpegRunExit,
}

impl RunHistory {
    fn pending_stuck(&mut self) -> Option<(u64, crate::history::EventKind)> {
        if self.stuck_emitted {
            return None;
        }
        let (seq, run) = self.identity?;
        let (at, reason) = self.stuck?;
        self.stuck_emitted = true;
        Some((
            at,
            crate::history::EventKind::FfmpegStuck { seq, run, reason },
        ))
    }
}

impl FfmpegRunHistory {
    pub fn attach(&self, seq: u64, run: u64) {
        let event = {
            let mut facts = self.0.lock().unwrap_or_else(|e| e.into_inner());
            // A delayed attach can never relabel the facts of another run.
            if facts
                .identity
                .is_some_and(|identity| identity != (seq, run))
            {
                return;
            }
            facts.identity = Some((seq, run));
            facts.pending_stuck()
        };
        if let Some((at, event)) = event {
            crate::history::emit_at(at, event);
        }
    }

    pub fn diagnostic(&self) -> Option<String> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .diagnostic
            .clone()
    }

    pub(crate) fn exit(&self, status: Option<std::process::ExitStatus>) -> FfmpegRunExit {
        let facts = self.0.lock().unwrap_or_else(|e| e.into_inner());
        FfmpegRunExit {
            status: facts.exit.status.or(status),
            stop_reason: facts.exit.stop_reason,
            terminated_by_supervisor: facts.exit.terminated_by_supervisor,
        }
    }

    fn record_diagnostic(&self, class: &str) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).diagnostic = Some(class.to_string());
    }

    fn record_stuck(&self, at: u64, reason: &'static str) {
        let event = {
            let mut facts = self.0.lock().unwrap_or_else(|e| e.into_inner());
            facts.stuck.get_or_insert((at, reason));
            facts.pending_stuck()
        };
        if let Some((at, event)) = event {
            crate::history::emit_at(at, event);
        }
    }

    fn record_exit_status(&self, status: std::process::ExitStatus, terminated_by_supervisor: bool) {
        let mut facts = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let replace = facts.exit.status.is_none_or(|previous| {
            (!terminated_by_supervisor, !status.success())
                > (!facts.exit.terminated_by_supervisor, !previous.success())
        });
        if replace {
            facts.exit.status = Some(status);
            facts.exit.terminated_by_supervisor = terminated_by_supervisor;
        }
    }

    fn record_stop_reason(&self, reason: FfmpegStopReason) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .exit
            .stop_reason
            .get_or_insert(reason);
    }
}

/// Immutable, non-secret identity captured from the selected stream, never
/// looked up from the next configuration by a delayed child or log writer.
#[derive(Clone)]
pub struct FfmpegStreamIdentity {
    node: String,
    platform: String,
    channel: String,
    history: Option<FfmpegRunHistory>,
    source: BroadcastSource,
    warnings: Arc<WarningTracker>,
}

impl FfmpegStreamIdentity {
    pub fn new(node: &str, platform: &str, channel: &str, channel_id: &str) -> Self {
        Self {
            node: safe_text(
                if node.trim().is_empty() {
                    "local"
                } else {
                    node
                },
                usize::MAX,
            ),
            platform: safe_text(platform, usize::MAX),
            channel: safe_text(
                if channel.is_empty() {
                    channel_id
                } else {
                    channel
                },
                24,
            ),
            history: None,
            source: BroadcastSource::new(platform, channel, channel_id, None),
            warnings: warning_tracker(),
        }
    }

    pub fn with_history(mut self, history: FfmpegRunHistory) -> Self {
        self.history = Some(history);
        self
    }

    pub(crate) fn with_episode_id(mut self, episode_id: Option<&str>) -> Self {
        self.source.episode_id = episode_id
            .filter(|id| !id.trim().is_empty())
            .map(str::to_owned);
        self
    }

    pub(crate) fn session_label(&self, session: Option<FfmpegSession>) -> String {
        match session {
            Some(session) => format!("{self}_{}", session.ordinal),
            None => format!("{self} 未建立会话"),
        }
    }
}

impl fmt::Display for FfmpegStreamIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] [{}] {}", self.node, self.platform, self.channel)
    }
}

#[derive(Clone)]
struct SessionLogContext {
    identity: Arc<FfmpegStreamIdentity>,
    session: FfmpegSession,
    warning_release: Option<PushWarningRelease>,
}

impl SessionLogContext {
    fn new(identity: FfmpegStreamIdentity, session: FfmpegSession) -> Self {
        let warning_release = identity.warnings.push_release_token(&identity.source);
        Self {
            identity: Arc::new(identity),
            session,
            warning_release,
        }
    }

    fn own_source(&self) -> SourceOwner {
        self.identity
            .warnings
            .own_source(self.session.id(), self.identity.source.clone())
    }
}

impl fmt::Display for SessionLogContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}_{}", self.identity, self.session.ordinal)
    }
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
enum ChildRole {
    Ingest,
    Ffmpeg(FfmpegStatsRole),
}

impl ChildRole {
    fn stats_role(self) -> Option<FfmpegStatsRole> {
        match self {
            Self::Ingest => None,
            Self::Ffmpeg(role) => Some(role),
        }
    }
}

impl fmt::Display for ChildRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Ingest => "摄取",
            Self::Ffmpeg(FfmpegStatsRole::Cache) => "缓存",
            Self::Ffmpeg(FfmpegStatsRole::Push) => "推流",
        })
    }
}

#[derive(Clone)]
struct ChildLogContext {
    session: SessionLogContext,
    role: ChildRole,
    pid: Option<u32>,
    started: Instant,
    exit_logged: Arc<AtomicBool>,
}

impl ChildLogContext {
    fn new(session: &SessionLogContext, role: ChildRole, pid: Option<u32>) -> Self {
        Self {
            session: session.clone(),
            role,
            pid,
            started: Instant::now(),
            exit_logged: Arc::new(AtomicBool::new(false)),
        }
    }

    fn pid_label(&self) -> String {
        self.pid
            .map_or_else(|| "未知".to_string(), |pid| pid.to_string())
    }

    fn started(&self) {
        let state = if matches!(self.role, ChildRole::Ffmpeg(FfmpegStatsRole::Cache)) {
            "；正在预缓冲，等待推流进程"
        } else {
            ""
        };
        tracing::info!("{self} 进程已启动（pid {}）{state}", self.pid_label());
    }

    fn exited(&self, status: &std::process::ExitStatus) {
        if self.exit_logged.swap(true, Ordering::AcqRel) {
            return;
        }
        let elapsed = human_duration(self.started.elapsed().as_secs() as i64);
        let description = exit_status(status);
        if status.success() {
            tracing::info!(
                "{self} 进程已退出（pid {}）{description}；已运行 {elapsed}",
                self.pid_label()
            );
        } else {
            tracing::warn!(
                "{self} 进程异常退出（pid {}）{description}；已运行 {elapsed}；等待复核直播状态",
                self.pid_label()
            );
        }
    }
}

impl fmt::Display for ChildLogContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.session, self.role)
    }
}

struct FfmpegChild {
    child: ManagedChild,
    log: ChildLogContext,
}

#[derive(Default)]
struct SessionTasks(
    Vec<JoinHandle<()>>,
    #[cfg(target_os = "linux")] Vec<handoff::reader::Reader>,
);

impl Drop for SessionTasks {
    fn drop(&mut self) {
        for task in &self.0 {
            task.abort();
        }
    }
}

/// Long preparation and cleanup futures may own the process lock. A fence
/// cancels those futures before acquiring the lock, without borrowing PIDs.
struct ProcessSupervisor {
    process: Mutex<Option<FfmpegProcess>>,
    fencing: watch::Sender<bool>,
    fence_lock: Mutex<()>,
}

impl Default for ProcessSupervisor {
    fn default() -> Self {
        Self {
            process: Mutex::new(None),
            fencing: watch::channel(false).0,
            fence_lock: Mutex::new(()),
        }
    }
}

impl ProcessSupervisor {
    async fn lock(&self) -> MutexGuard<'_, Option<FfmpegProcess>> {
        self.process.lock().await
    }

    fn admit_launch(
        &self,
        supervisor: &MutexGuard<'_, Option<FfmpegProcess>>,
        generation: u64,
    ) -> bool {
        let fencing = self.fencing.borrow();
        if *fencing || supervisor.is_some() || stop_restart_generation() != generation {
            return false;
        }
        MANUAL_STOP.store(false, Ordering::SeqCst);
        MANUAL_RESTART.store(false, Ordering::SeqCst);
        true
    }

    async fn interruptible<T>(&self, work: impl Future<Output = T>) -> Option<T> {
        let mut fence = self.fencing.subscribe();
        if *fence.borrow_and_update() {
            return None;
        }
        tokio::select! {
            biased;
            _ = fence.changed() => None,
            result = work => Some(result),
        }
    }

    fn spawn(&self, command: &mut Command) -> std::io::Result<Child> {
        // Serialize the spawn syscall with fence admission. A child spawned
        // just before admission is owned by its interruptible future or the
        // supervisor; either path retains kill_on_drop through cancellation.
        let fencing = self.fencing.borrow();
        if *fencing {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "推流已隔离",
            ));
        }
        command.spawn()
    }

    async fn stop_matching(
        &self,
        expected: Option<FfmpegSession>,
        manual: bool,
        reason: Option<FfmpegStopReason>,
        cleanup: impl Future<Output = ()>,
    ) -> bool {
        self.interruptible(async {
            let mut supervisor = self.lock().await;
            if expected.is_some_and(|session| matching_process(&mut supervisor, session).is_none())
            {
                return false;
            }
            if manual {
                MANUAL_STOP.store(true, Ordering::SeqCst);
                bump_stop_restart_generation();
            }
            if let (Some(reason), Some(process)) = (reason, supervisor.as_mut()) {
                let _ = process.try_exit();
                let stop_applies = reason == FfmpegStopReason::StartupFailed
                    || process
                        .children
                        .iter()
                        .any(|child| child.child.id().is_some());
                if stop_applies {
                    if let Some(history) = &process.log.identity.history {
                        history.record_stop_reason(reason);
                    }
                }
            }
            stop_locked(&mut supervisor, manual.then_some("主动停止请求")).await;
            cleanup.await;
            true
        })
        .await
        .unwrap_or(false)
    }

    async fn transition(
        &self,
        session: FfmpegSession,
        prepare: impl Future<Output = bool>,
    ) -> bool {
        self.interruptible(async {
            let mut supervisor = self.lock().await;
            if matching_process(&mut supervisor, session).is_none() || !prepare.await {
                return false;
            }
            stop_locked(&mut supervisor, Some("切换准备完成")).await;
            true
        })
        .await
        .unwrap_or(false)
    }

    async fn fence(&self) {
        let _exclusive = self.fence_lock.lock().await;
        self.fencing.send_replace(true);
        let mut supervisor = self.lock().await;
        let mut kill_failures = Vec::new();
        let mut fenced = None;
        if let Some(mut process) = supervisor.take() {
            #[cfg(target_os = "linux")]
            crate::cluster::restart::cancel(process.session.id());
            // Send every publishing child its kill signal before any ingest,
            // process-reaping or filesystem work can delay another publisher.
            for child in &mut process.children {
                if let Err(error) = child.child.start_kill() {
                    kill_failures.push((child.log.clone(), error));
                }
            }
            drop(std::mem::take(&mut process.tasks));
            #[cfg(target_os = "linux")]
            if let Some(guardian) = process.restart_guardian.as_mut() {
                if let Some(ingest) = process.ingest.as_ref() {
                    ingest.signal_group();
                }
                guardian.finish_stopped().await;
                process.restart_guardian = None;
            }
            let cache_dir = process.cache_dir.take();
            fenced = Some((process.log.clone(), process.roles_label()));
            // Owned children kill on drop; IngestProcess also kills its group.
            drop(process);
            if let Some(cache_dir) = cache_dir {
                tokio::spawn(async move {
                    let _ = tokio::fs::remove_dir_all(cache_dir).await;
                });
            }
        }
        reset_stopped_tracking_state();
        // Startup still rechecks the runtime's execution fence under this lock.
        self.fencing.send_replace(false);
        drop(supervisor);
        drop(_exclusive);

        // A slow writer must not delay another kill, ingest-group drop, or the
        // release of either supervisor lock. These snapshots retain ownership.
        for (log, error) in kill_failures {
            tracing::warn!(
                "{log} 隔离时发送终止信号失败（pid {}）：{}",
                log.pid_label(),
                safe_diagnostic(&error.to_string())
            );
        }
        if let Some((context, roles)) = fenced {
            tracing::info!("{context} 会话执行已隔离（角色 {roles}）；已请求终止子进程");
        }
    }
}

// Represents a managed ffmpeg process
pub struct FfmpegProcess {
    session: FfmpegSession,
    log: SessionLogContext,
    tasks: SessionTasks,
    children: Vec<FfmpegChild>,
    ingest: Option<IngestProcess>,
    pid: Option<u32>,
    cache_dir: Option<PathBuf>,
    capture: frame::Launch,
    _warning_owner: Option<SourceOwner>,
    #[cfg(target_os = "linux")]
    restart_guardian: Option<handoff::guardian::Guardian>,
}

impl FfmpegProcess {
    fn try_exit(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        let mut exit_status = None;
        let mut wait_error = None;
        for child in &mut self.children {
            match child.child.try_wait() {
                Ok(Some(status)) => {
                    child.log.exited(&status);
                    if exit_status
                        .is_none_or(|previous: std::process::ExitStatus| previous.success())
                    {
                        exit_status = Some(status);
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::error!(
                        "{} 检查进程状态失败（pid {}）：{}",
                        child.log,
                        child.log.pid_label(),
                        safe_diagnostic(&error.to_string())
                    );
                    wait_error = Some(error);
                }
            }
        }
        if let Some(status) = exit_status {
            if let Some(history) = &self.log.identity.history {
                history.record_exit_status(status, false);
            }
            Ok(Some(status))
        } else if let Some(error) = wait_error {
            Err(error)
        } else {
            Ok(None)
        }
    }

    fn roles_label(&self) -> String {
        self.ingest
            .iter()
            .map(|ingest| ingest.1.role)
            .chain(self.children.iter().map(|child| child.log.role))
            .map(|role| role.to_string())
            .collect::<Vec<_>>()
            .join("/")
    }

    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    pub async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        if let Some(child) = self.children.first_mut() {
            child.child.wait().await
        } else {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "no ffmpeg child process",
            ))
        }
    }

    pub async fn kill(&mut self) -> std::io::Result<()> {
        let mut result = Ok(());
        #[cfg(target_os = "linux")]
        if let Some(guardian) = self.restart_guardian.as_mut() {
            if let Some(ingest) = self.ingest.as_ref() {
                ingest.signal_group();
            }
            for child in &mut self.children {
                let _ = child.child.start_kill();
            }
            // Children/groups have been signalled but no leader was reaped.
            // Finish the other cleanup owner before numeric group reuse is possible.
            guardian.finish_stopped().await;
            self.restart_guardian = None;
        }
        if let Some(ingest) = self.ingest.as_mut() {
            kill_child_tree(ingest).await;
        }
        for child in &mut self.children {
            match child.child.kill_with_status().await {
                Ok((status, killed)) => {
                    if let Some(history) = &self.log.identity.history {
                        history.record_exit_status(status, killed);
                    }
                    if !killed {
                        child.log.exited(&status);
                    }
                }
                Err(error) => {
                    result = Err(std::io::Error::new(
                        error.kind(),
                        format!(
                            "{} pid={}；{}",
                            child.log.role,
                            child.log.pid_label(),
                            safe_diagnostic(&error.to_string())
                        ),
                    ));
                }
            }
        }
        result
    }
}

fn matching_process(
    supervisor: &mut Option<FfmpegProcess>,
    session: FfmpegSession,
) -> Option<&mut FfmpegProcess> {
    supervisor
        .as_mut()
        .filter(|process| process.session == session)
}

pub async fn current_ffmpeg_session() -> Option<FfmpegSession> {
    FFMPEG_SUPERVISOR
        .lock()
        .await
        .as_ref()
        .map(|process| process.session)
}

pub(crate) async fn with_ffmpeg_session<T>(
    session: FfmpegSession,
    action: impl FnOnce() -> T,
) -> Option<T> {
    let mut supervisor = FFMPEG_SUPERVISOR.lock().await;
    matching_process(&mut supervisor, session)?;
    Some(action())
}

/// Register work while checking ownership under the supervisor lock.
pub async fn spawn_session_task(
    session: FfmpegSession,
    task: impl Future<Output = ()> + Send + 'static,
) {
    let mut supervisor = FFMPEG_SUPERVISOR.lock().await;
    if let Some(process) = matching_process(&mut supervisor, session) {
        process.tasks.0.push(tokio::spawn(task));
    }
}

// Own the process group as well as the direct child: cancellation during startup
// must also terminate streamlink's muxer.
struct IngestProcess(ManagedChild, ChildLogContext);

impl IngestProcess {
    #[cfg(target_os = "linux")]
    fn signal_group(&self) {
        if let Some(pid) = self.0.id() {
            // SAFETY: this owned, unreaped child is its own ingest group leader.
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
        }
    }
}

impl Drop for IngestProcess {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.0.id() {
            // SAFETY: spawn_piped_ingest creates a separate process group whose
            // ID is the unreaped child's PID. No borrowed memory crosses FFI.
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
        }
    }
}

async fn kill_child_tree(child: &mut IngestProcess) {
    if let Some(pid) = child.0.id() {
        #[cfg(unix)]
        {
            // SAFETY: this child is the leader of its own process group.
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
        }
        #[cfg(windows)]
        {
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                Command::new("taskkill")
                    .args(["/F", "/T", "/PID", &pid.to_string()])
                    .kill_on_drop(true)
                    .output(),
            )
            .await;
        }
    }
    let kill_result = child.0.kill().await;
    let wait_result = child.0.wait().await;
    if let Err(error) = kill_result {
        tracing::warn!(
            "{} 停止摄取失败；{}",
            child.1,
            safe_diagnostic(&error.to_string())
        );
    }
    match wait_result {
        Ok(status) => tracing::debug!(
            "{} 进程已回收（pid {}）{}；会话清理",
            child.1,
            child.1.pid_label(),
            exit_status(&status)
        ),
        Err(error) => tracing::warn!(
            "{} 回收摄取进程失败；{}",
            child.1,
            safe_diagnostic(&error.to_string())
        ),
    }
}

#[cfg(unix)]
fn configure_ingest_process_group(cmd: &mut Command) {
    cmd.process_group(0);
}

// Windows has no process group to join; the ingest child is stopped through the
// job object that `configure_tokio_no_window` creates instead.
#[cfg(not(unix))]
fn configure_ingest_process_group(_cmd: &mut Command) {}

async fn spawn_piped_ingest(
    ingest: &PipedIngest,
    log_level: &str,
    context: &SessionLogContext,
    tasks: &mut SessionTasks,
) -> Option<(IngestProcess, tokio::process::ChildStdout)> {
    let mut cmd = Command::new(&ingest.program);
    configure_tokio_no_window(&mut cmd);
    configure_ingest_process_group(&mut cmd);
    cmd.args(&ingest.args)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    if context
        .identity
        .warnings
        .snapshot()
        .holds(&context.identity.source)
    {
        return None;
    }
    match FFMPEG_SUPERVISOR.spawn(&mut cmd) {
        Ok(mut child) => {
            let log = ChildLogContext::new(context, ChildRole::Ingest, child.id());
            log.started();
            if let Some(pid) = child.id() {
                set_high_priority(pid);
            }
            if let Some(stderr) = child.stderr.take() {
                attach_stderr_monitor(tasks, stderr, log_level.to_string(), log.clone());
            }
            let stdout = child.stdout.take()?;
            Some((IngestProcess(child.into(), log), stdout))
        }
        Err(e) => {
            tracing::error!(
                "{context} 摄取进程启动失败；{}",
                safe_diagnostic(&e.to_string())
            );
            None
        }
    }
}

fn pipe_ingest_stdout(
    cmd: &mut Command,
    stdout: tokio::process::ChildStdout,
    context: &SessionLogContext,
) -> bool {
    match TryInto::<Stdio>::try_into(stdout) {
        Ok(stdio) => {
            cmd.stdin(stdio);
            true
        }
        Err(e) => {
            tracing::error!(
                "{context} 无法连接摄取管道；{}",
                safe_diagnostic(&e.to_string())
            );
            false
        }
    }
}

fn append_source_input(
    cmd: &mut Command,
    source: &FfmpegSource,
    proxy: Option<&str>,
    use_re: bool,
) {
    match source {
        FfmpegSource::HlsUrl(url) => {
            if let Some(proxy_url) = proxy {
                cmd.arg("-http_proxy").arg(proxy_url);
            }
            disable_remote_hls_keepalive(cmd);
            if use_re {
                cmd.arg("-re");
            }
            cmd.arg("-fflags").arg("+genpts").arg("-i").arg(url);
        }
        FfmpegSource::Piped(_) => {
            cmd.arg("-fflags")
                .arg("+genpts")
                .arg("-f")
                .arg("mpegts")
                .arg("-i")
                .arg("pipe:0");
        }
    }
}

// Helper function to get ffmpeg command path
fn get_ffmpeg_command() -> String {
    executable_command("ffmpeg.exe", "ffmpeg")
}

// Check if ffmpeg is running via supervisor
pub async fn is_ffmpeg_running() -> bool {
    let supervisor = FFMPEG_SUPERVISOR.lock().await;
    supervisor.is_some()
}

// Check if ffmpeg was stopped manually
pub fn was_manual_stop() -> bool {
    MANUAL_STOP.load(Ordering::SeqCst)
}

// Clear manual stop flag
pub fn clear_manual_stop() {
    MANUAL_STOP.store(false, Ordering::SeqCst);
}

// Set manual restart flag (force immediate restart)
pub fn set_manual_restart() {
    // Final same-PID exec holds a short fencing read borrow. Commit this intent
    // under the matching writer so it cannot land between validation and exec.
    // The fence value stays unchanged: this is not an execution-fence event.
    FFMPEG_SUPERVISOR.fencing.send_if_modified(|_| {
        MANUAL_RESTART.store(true, Ordering::SeqCst);
        bump_stop_restart_generation();
        false
    });
}

fn bump_stop_restart_generation() {
    STOP_RESTART_GENERATION.fetch_add(1, Ordering::SeqCst);
}

/// Current stop/restart generation; see `STOP_RESTART_GENERATION`.
pub fn stop_restart_generation() -> u64 {
    STOP_RESTART_GENERATION.load(Ordering::SeqCst)
}

// Check if manual restart was requested
pub fn was_manual_restart() -> bool {
    MANUAL_RESTART.load(Ordering::SeqCst)
}

// Clear manual restart flag
pub fn clear_manual_restart() {
    MANUAL_RESTART.store(false, Ordering::SeqCst);
}

// Get current ffmpeg push speed (lock-free read)
pub fn get_ffmpeg_speed() -> Option<f32> {
    let bits = FFMPEG_SPEED.load(Ordering::Relaxed);
    if bits == 0 {
        None
    } else {
        Some(f32::from_bits(bits))
    }
}

// Get current ffmpeg HLS cache writer speed (lock-free read)
pub fn get_ffmpeg_cache_speed() -> Option<f32> {
    let bits = FFMPEG_CACHE_SPEED.load(Ordering::Relaxed);
    if bits == 0 {
        None
    } else {
        Some(f32::from_bits(bits))
    }
}

pub fn is_ffmpeg_hls_cache_active() -> bool {
    FFMPEG_HLS_CACHE_ACTIVE.load(Ordering::Relaxed)
}

#[derive(Clone, Debug, Default)]
pub struct FfmpegNetworkStats {
    pub push_bitrate_kbps: Option<f32>,
    pub cache_bitrate_kbps: Option<f32>,
    pub push_fps: Option<f32>,
    pub push_frame: Option<u64>,
    pub push_time_secs: Option<u32>,
    pub cache_time_secs: Option<u32>,
    pub push_bitrate_history: Vec<f32>,
    pub cache_bitrate_history: Vec<f32>,
}

pub fn get_ffmpeg_network_stats() -> FfmpegNetworkStats {
    let (push_bitrate_history, cache_bitrate_history) = snapshot_bitrate_history();
    FfmpegNetworkStats {
        push_bitrate_kbps: f32_from_atomic_bits(&FFMPEG_BITRATE_KBPS),
        cache_bitrate_kbps: f32_from_atomic_bits(&FFMPEG_CACHE_BITRATE_KBPS),
        push_fps: optional_f32_from_atomic_bits(&FFMPEG_PUSH_FPS),
        push_frame: optional_u64_from_atomic(&FFMPEG_PUSH_FRAME),
        push_time_secs: optional_u32_from_atomic(&LAST_STREAM_TIME),
        cache_time_secs: optional_u32_from_atomic(&FFMPEG_CACHE_TIME_SECS),
        push_bitrate_history,
        cache_bitrate_history,
    }
}

fn f32_from_atomic_bits(value: &AtomicU32) -> Option<f32> {
    let bits = value.load(Ordering::Relaxed);
    if bits == 0 {
        None
    } else {
        Some(f32::from_bits(bits))
    }
}

fn optional_f32_from_atomic_bits(value: &AtomicU32) -> Option<f32> {
    let bits = value.load(Ordering::Relaxed);
    if bits == OPTIONAL_F32_NONE_BITS {
        return None;
    }

    let value = f32::from_bits(bits);
    value.is_finite().then_some(value)
}

fn optional_u64_from_atomic(value: &AtomicU64) -> Option<u64> {
    let value = value.load(Ordering::Relaxed);
    (value != OPTIONAL_U64_NONE).then_some(value)
}

fn optional_u32_from_atomic(value: &AtomicU32) -> Option<u32> {
    let value = value.load(Ordering::Relaxed);
    (value > 0).then_some(value)
}

fn unix_time_secs_from(time: std::time::SystemTime) -> u32 {
    time.duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs().min(u32::MAX as u64) as u32)
        .unwrap_or(0)
}

fn unix_time_secs() -> u32 {
    unix_time_secs_from(std::time::SystemTime::now())
}

// Update last stats progress time (lock-free write).
fn update_progress_time(role: Option<FfmpegStatsRole>) {
    let now = unix_time_secs();
    LAST_PROGRESS_TIME.store(now, Ordering::Relaxed);
    match role {
        Some(FfmpegStatsRole::Push) => LAST_PUSH_PROGRESS_TIME.store(now, Ordering::Relaxed),
        Some(FfmpegStatsRole::Cache) => LAST_CACHE_PROGRESS_TIME.store(now, Ordering::Relaxed),
        None => {}
    }
}

fn mark_push_process_started() {
    FFMPEG_PUSH_ACTIVE.store(true, Ordering::Relaxed);
    FFMPEG_PUSH_STARTED_AT.store(unix_time_secs(), Ordering::Relaxed);
}

// Update stream time tracking (lock-free write)
fn update_stream_time(stream_time_secs: u32) {
    let last_time = LAST_STREAM_TIME.load(Ordering::Relaxed);

    // Only update if time has actually progressed
    if stream_time_secs > last_time {
        LAST_STREAM_TIME.store(stream_time_secs, Ordering::Relaxed);

        // Update the timestamp when stream time last changed
        let now = unix_time_secs();
        LAST_STREAM_TIME_UPDATE.store(now, Ordering::Relaxed);
    }
}

/// A frozen stream clock only means a wedged push while data still flows.
/// Once the transfer is idle the source ended, and the idle-drain check owns
/// that case with its normal-end severity instead of an ERROR stall.
fn frozen_clock_is_a_stall(hls_cache_active: bool, transfer_idle: bool) -> bool {
    !hls_cache_active && !transfer_idle
}

fn is_network_transfer_idle(
    hls_cache_active: bool,
    push_active: bool,
    push_bitrate_kbps: f32,
    cache_bitrate_kbps: f32,
) -> bool {
    if hls_cache_active && !push_active {
        return false;
    }

    if hls_cache_active {
        push_bitrate_kbps < NETWORK_IDLE_BITRATE_KBPS
            && cache_bitrate_kbps < NETWORK_IDLE_BITRATE_KBPS
    } else {
        push_bitrate_kbps < NETWORK_IDLE_BITRATE_KBPS
    }
}

fn update_network_idle_tracking(idle: bool) {
    let now = unix_time_secs();
    if idle {
        NETWORK_IDLE_SINCE
            .compare_exchange(0, now, Ordering::Relaxed, Ordering::Relaxed)
            .ok();
    } else {
        NETWORK_IDLE_SINCE.store(0, Ordering::Relaxed);
    }
}

// Update low-speed tracking: record when speed first drops below threshold, clear when it recovers
fn update_speed_tracking(speed: f32) {
    let now = unix_time_secs();
    if speed < LOW_SPEED_THRESHOLD {
        // Only set the timestamp if not already tracking a low-speed period
        LOW_SPEED_SINCE
            .compare_exchange(0, now, Ordering::Relaxed, Ordering::Relaxed)
            .ok();
    } else {
        LOW_SPEED_SINCE.store(0, Ordering::Relaxed);
    }
}

// Check if ffmpeg has made progress recently (within timeout seconds)
// This checks: 1) stats updates, 2) stream time progression, 3) sustained low speed
fn check_ffmpeg_stuck(timeout_secs: u64) -> Option<StuckReason> {
    let now = unix_time_secs();
    let hls_cache_active = FFMPEG_HLS_CACHE_ACTIVE.load(Ordering::Relaxed);
    let push_active = FFMPEG_PUSH_ACTIVE.load(Ordering::Relaxed);

    let (last_progress, stats_source) = if hls_cache_active && !push_active {
        let cache_progress = LAST_CACHE_PROGRESS_TIME.load(Ordering::Relaxed);
        if cache_progress > 0 {
            (cache_progress, "HLS 缓存写入")
        } else {
            (LAST_PROGRESS_TIME.load(Ordering::Relaxed), "HLS 缓存写入")
        }
    } else {
        let push_progress = LAST_PUSH_PROGRESS_TIME.load(Ordering::Relaxed);
        if push_progress > 0 {
            (push_progress, "推流")
        } else {
            (FFMPEG_PUSH_STARTED_AT.load(Ordering::Relaxed), "推流")
        }
    };

    if last_progress == 0 {
        // No progress recorded yet, not stuck
        return None;
    }

    // Check if we're getting stats updates
    let stats_elapsed = now.saturating_sub(last_progress);
    if stats_elapsed > timeout_secs as u32 {
        return Some(StuckReason::NoStats {
            elapsed_secs: stats_elapsed,
            source: stats_source,
        });
    }

    // In cached HLS mode the delayed reader may report a steady speed/bitrate
    // while its input playlist advances by segment cadence, so stream timestamp
    // freezes alone are not a reliable stuck signal during live playback.
    // A frozen clock while data still flows is a wedged push. Once the transfer
    // is idle the source simply ended: the idle-drain check below owns that
    // case, reports it as a normal end, and fires on the same 10 s threshold,
    // so end-of-stream shutdown stays just as fast.
    let push_bitrate_kbps = f32_from_atomic_bits(&FFMPEG_BITRATE_KBPS).unwrap_or(0.0);
    let cache_bitrate_kbps = f32_from_atomic_bits(&FFMPEG_CACHE_BITRATE_KBPS).unwrap_or(0.0);
    let transfer_idle = is_network_transfer_idle(
        hls_cache_active,
        push_active,
        push_bitrate_kbps,
        cache_bitrate_kbps,
    );
    update_network_idle_tracking(transfer_idle);

    let check_stream_time_frozen = frozen_clock_is_a_stall(hls_cache_active, transfer_idle);

    if check_stream_time_frozen {
        let last_stream_update = LAST_STREAM_TIME_UPDATE.load(Ordering::Relaxed);
        if last_stream_update > 0 {
            let stream_time_elapsed = now.saturating_sub(last_stream_update);

            if stream_time_elapsed > STREAM_TIME_FROZEN_SECS {
                return Some(StuckReason::StreamTimeFrozen {
                    elapsed_secs: stream_time_elapsed,
                });
            }
        }
    }

    if transfer_idle {
        let idle_since = NETWORK_IDLE_SINCE.load(Ordering::Relaxed);
        if idle_since > 0 {
            let idle_elapsed = now.saturating_sub(idle_since);
            if idle_elapsed >= IDLE_DRAIN_TIMEOUT_SECS {
                return Some(StuckReason::IdleDrain {
                    elapsed_secs: idle_elapsed,
                });
            }
        }
    }

    // A decaying speed with zero TX/RX is normal end-of-stream drain, not a stall.
    if !transfer_idle {
        let low_speed_since = LOW_SPEED_SINCE.load(Ordering::Relaxed);
        if low_speed_since > 0 {
            let low_speed_elapsed = now.saturating_sub(low_speed_since);
            if low_speed_elapsed > LOW_SPEED_TIMEOUT_SECS {
                return Some(StuckReason::LowSpeed {
                    elapsed_secs: low_speed_elapsed,
                });
            }
        }
    }

    None
}

pub async fn is_ffmpeg_stuck(timeout_secs: u64) -> bool {
    check_ffmpeg_stuck(timeout_secs).is_some()
}

/// Stops the supervised ffmpeg process
pub async fn stop_ffmpeg() {
    stop_ffmpeg_internal(true).await;
}

/// Emergency execution fence. Unlike normal stop, cancels preparation/cleanup
/// waits and signals all owned publishing children without waiting for reaping.
/// The task survives cancellation of the watchdog or requesting HTTP handler.
pub async fn fence_ffmpeg() {
    let _ = tokio::spawn(async { FFMPEG_SUPERVISOR.fence().await }).await;
}

/// Internal stop function with manual flag
async fn stop_ffmpeg_internal(manual: bool) {
    stop_ffmpeg_matching(None, manual, None, async {}).await;
}

async fn stop_ffmpeg_session(session: FfmpegSession) -> bool {
    stop_ffmpeg_matching(Some(session), false, None, async {}).await
}

async fn stop_ffmpeg_session_for(session: FfmpegSession, reason: FfmpegStopReason) -> bool {
    stop_ffmpeg_matching(Some(session), false, Some(reason), async {}).await
}

/// Keep replacement startup excluded until the session's external cleanup has
/// finished (for example stopping its Bilibili room).
pub async fn stop_ffmpeg_session_with(
    session: FfmpegSession,
    cleanup: impl Future<Output = ()> + Send + 'static,
) -> bool {
    stop_ffmpeg_matching(Some(session), false, None, cleanup).await
}

async fn stop_ffmpeg_matching(
    expected: Option<FfmpegSession>,
    manual: bool,
    reason: Option<FfmpegStopReason>,
    cleanup: impl Future<Output = ()> + Send + 'static,
) -> bool {
    // The cleanup survives cancellation of the requesting session task. An
    // execution fence may interrupt it to stop every publisher promptly.
    tokio::spawn(async move {
        FFMPEG_SUPERVISOR
            .stop_matching(expected, manual, reason, cleanup)
            .await
    })
    .await
    .unwrap_or(false)
}

/// Keep a stream running when preparation fails, and fence the entire
/// preparation/stop sequence against replacement by another session.
pub async fn transition_ffmpeg_session(
    session: FfmpegSession,
    prepare: impl Future<Output = bool> + Send + 'static,
) -> bool {
    tokio::spawn(async move { FFMPEG_SUPERVISOR.transition(session, prepare).await })
        .await
        .unwrap_or(false)
}

async fn stop_locked(supervisor: &mut Option<FfmpegProcess>, reason: Option<&str>) {
    if let Some(mut process) = supervisor.take() {
        #[cfg(target_os = "linux")]
        crate::cluster::restart::cancel(process.session.id());
        // Abort readers/monitors before clearing shared state. Every child
        // also has kill_on_drop enabled in case this runtime shuts down.
        drop(std::mem::take(&mut process.tasks));
        if let Err(error) = process.kill().await {
            tracing::warn!(
                "{} 子进程清理失败；{}",
                process.log,
                safe_diagnostic(&error.to_string())
            );
        } else if let Some(reason) = reason {
            // Ingest cleanup reports its own failures; kill() only confirms
            // that every ffmpeg child stopped successfully.
            let stopped_roles = process
                .children
                .iter()
                .map(|child| child.log.role.to_string())
                .collect::<Vec<_>>()
                .join("/");
            tracing::info!(
                "{} ffmpeg 子进程已停止；原因：{reason}；角色 {stopped_roles}",
                process.log,
            );
        }
        if let Some(cache_dir) = process.cache_dir.take() {
            if let Err(error) = tokio::fs::remove_dir_all(&cache_dir).await {
                tracing::warn!(
                    "{} 缓存清理失败；{}",
                    process.log,
                    safe_diagnostic(&error.to_string())
                );
            }
        }
    }
    reset_stopped_tracking_state();
}

fn reset_stopped_tracking_state() {
    // Clear speed, progress time, and rendered stats when ffmpeg stops.
    reset_stats_display();
    FFMPEG_SPEED.store(0, Ordering::Relaxed);
    FFMPEG_CACHE_SPEED.store(0, Ordering::Relaxed);
    FFMPEG_BITRATE_KBPS.store(0, Ordering::Relaxed);
    FFMPEG_CACHE_BITRATE_KBPS.store(0, Ordering::Relaxed);
    FFMPEG_PUSH_FPS.store(OPTIONAL_F32_NONE_BITS, Ordering::Relaxed);
    FFMPEG_TOTAL_BYTES.store(0, Ordering::Relaxed);
    FFMPEG_CACHE_TOTAL_BYTES.store(0, Ordering::Relaxed);
    FFMPEG_PUSH_FRAME.store(OPTIONAL_U64_NONE, Ordering::Relaxed);
    FFMPEG_LAST_SAMPLE_MS.store(0, Ordering::Relaxed);
    FFMPEG_CACHE_LAST_SAMPLE_MS.store(0, Ordering::Relaxed);
    FFMPEG_HLS_CACHE_ACTIVE.store(false, Ordering::Relaxed);
    FFMPEG_PUSH_ACTIVE.store(false, Ordering::Relaxed);
    FFMPEG_PUSH_STARTED_AT.store(0, Ordering::Relaxed);
    LAST_PROGRESS_TIME.store(0, Ordering::Relaxed);
    LAST_PUSH_PROGRESS_TIME.store(0, Ordering::Relaxed);
    LAST_CACHE_PROGRESS_TIME.store(0, Ordering::Relaxed);
    LAST_STREAM_TIME.store(0, Ordering::Relaxed);
    FFMPEG_CACHE_TIME_SECS.store(0, Ordering::Relaxed);
    LAST_STREAM_TIME_UPDATE.store(0, Ordering::Relaxed);
    LOW_SPEED_SINCE.store(0, Ordering::Relaxed);
    NETWORK_IDLE_SINCE.store(0, Ordering::Relaxed);
}

const NETWORK_PANEL_WIDTH: usize = 72;
const NETWORK_PANEL_CONTENT_WIDTH: usize = NETWORK_PANEL_WIDTH - 4;
const NETWORK_GRAPH_WIDTH: usize = NETWORK_PANEL_CONTENT_WIDTH - 9;
const NETWORK_HISTORY_LIMIT: usize = 60;
const NETWORK_SAMPLE_GAP_LIMIT_MS: u64 = 10_000;
const NETWORK_MIN_SAMPLE_INTERVAL_MS: u64 = 250;
const NETWORK_HISTORY_SAMPLE_MS: u64 = 1000;
const NETWORK_HISTORY_WINDOW_SECS: usize =
    (NETWORK_HISTORY_LIMIT as u64 * NETWORK_HISTORY_SAMPLE_MS / 1000) as usize;
const CACHE_BYTE_SAMPLE_INTERVAL_MS: u64 = 1000;
const CACHE_RATE_WINDOW_MS: u64 = 5_000;
const OPTIONAL_F32_NONE_BITS: u32 = u32::MAX;
const OPTIONAL_U64_NONE: u64 = u64::MAX;

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
enum FfmpegStatsRole {
    Cache,
    Push,
}

#[derive(Clone, Default)]
struct FfmpegStatsSample {
    frame: Option<u64>,
    fps: Option<f32>,
    time: Option<String>,
    output_size_bytes: Option<u64>,
    bitrate: Option<String>,
    bitrate_kbps: Option<f32>,
    speed: Option<f32>,
    stream_time_secs: Option<u32>,
}

#[derive(Default)]
struct FfmpegStatsDisplay {
    cache: Option<FfmpegStatsSample>,
    push: Option<FfmpegStatsSample>,
    cache_history: Vec<f32>,
    push_history: Vec<f32>,
    last_history_sample_ms: u64,
    rendered_lines: usize,
    enabled: bool,
}

impl FfmpegStatsDisplay {
    fn reset(&mut self) {
        self.clear_rendered();
        *self = Self {
            enabled: std::io::stderr().is_terminal(),
            ..Self::default()
        };
    }

    fn clear_rendered(&mut self) {
        if self.rendered_lines > 0 && self.enabled {
            eprint!("\x1b[?25l\x1b[{}F\x1b[J\x1b[?25h", self.rendered_lines);
            let _ = std::io::stderr().flush();
        }
        self.rendered_lines = 0;
    }

    fn update(&mut self, role: FfmpegStatsRole, sample: FfmpegStatsSample) {
        match role {
            FfmpegStatsRole::Cache => {
                let merged = self.cache.get_or_insert_with(FfmpegStatsSample::default);
                if sample.time.is_some() {
                    merged.time = sample.time;
                    merged.stream_time_secs = sample.stream_time_secs;
                }
                if sample.speed.is_some() {
                    merged.speed = sample.speed;
                }
                if sample.frame.is_some() {
                    merged.frame = sample.frame;
                }
                if sample.fps.is_some() {
                    merged.fps = sample.fps;
                }
                if sample.bitrate_kbps.is_some() {
                    merged.bitrate = sample.bitrate;
                    merged.bitrate_kbps = sample.bitrate_kbps;
                }
            }
            FfmpegStatsRole::Push => {
                let merged = self.push.get_or_insert_with(FfmpegStatsSample::default);
                merge_stats_sample(merged, sample);
            }
        }
        self.record();
    }

    fn update_cache_bitrate(&mut self, bitrate_kbps: f32) {
        let sample = self.cache.get_or_insert_with(FfmpegStatsSample::default);
        if bitrate_kbps > 0.0 {
            sample.bitrate = Some(format_network_rate(bitrate_kbps));
            sample.bitrate_kbps = Some(bitrate_kbps);
        } else {
            sample.bitrate = None;
            sample.bitrate_kbps = None;
        }
        self.record();
    }

    fn record(&mut self) {
        self.sample_history();
        self.render();
    }

    fn render(&mut self) {
        if !self.enabled {
            return;
        }

        let scale_kbps = self
            .cache_history
            .iter()
            .chain(self.push_history.iter())
            .copied()
            .fold(0.0_f32, f32::max)
            .max(1.0);

        let lines = [
            network_top_border(),
            network_content_line(&format!(
                "Auto scale {:>12}  {:>4}",
                format_network_rate(scale_kbps),
                format!("{}s", NETWORK_HISTORY_WINDOW_SECS)
            )),
            network_content_line(&Self::meter_row("Cache RX", self.cache.as_ref(), false)),
            network_content_line(&Self::rx_graph_row("RX", &self.cache_history, scale_kbps)),
            network_content_line(&Self::zero_axis_row()),
            network_content_line(&Self::tx_graph_row("TX", &self.push_history, scale_kbps)),
            network_content_line(&Self::meter_row("RTMP TX", self.push.as_ref(), true)),
            network_bottom_border(),
        ];

        let mut output = String::new();
        output.push_str("\x1b[?25l");
        if self.rendered_lines > 0 {
            output.push_str(&format!("\x1b[{}F", self.rendered_lines));
        }
        for (index, line) in lines.iter().enumerate() {
            if index == 0 {
                output.push_str(&format!("\x1b[2K\x1b[1m{}\n", line));
            } else if index == lines.len() - 1 {
                output.push_str(&format!("\x1b[2K{}\x1b[0m\n", line));
            } else {
                output.push_str(&format!("\x1b[2K{}\n", line));
            }
        }
        output.push_str("\x1b[?25h");
        eprint!("{}", output);
        let _ = std::io::stderr().flush();
        self.rendered_lines = lines.len();
    }

    fn sample_history(&mut self) {
        let now = now_millis();
        if self.last_history_sample_ms != 0
            && now.saturating_sub(self.last_history_sample_ms) < NETWORK_HISTORY_SAMPLE_MS
        {
            return;
        }
        self.last_history_sample_ms = now;
        push_history_sample(
            &mut self.cache_history,
            self.cache
                .as_ref()
                .and_then(|s| s.bitrate_kbps)
                .unwrap_or(0.0),
        );
        push_history_sample(
            &mut self.push_history,
            self.push
                .as_ref()
                .and_then(|s| s.bitrate_kbps)
                .unwrap_or(0.0),
        );
    }

    fn meter_row(label: &str, sample: Option<&FfmpegStatsSample>, show_fps: bool) -> String {
        let bitrate = sample
            .and_then(|s| s.bitrate_kbps)
            .map(format_network_rate)
            .unwrap_or_else(|| "-".to_string());
        let speed = sample
            .and_then(|s| s.speed.map(|v| format!("{:.2}x", v)))
            .unwrap_or_else(|| "-".to_string());
        let time = sample
            .and_then(|s| s.stream_time_secs)
            .map(format_stream_time)
            .unwrap_or_else(|| "-".to_string());
        let line = if show_fps {
            let fps = sample
                .and_then(|s| s.fps.filter(|fps| fps.is_finite() && *fps >= 0.0))
                .map(format_fps_label)
                .unwrap_or_else(|| "- fps".to_string());
            format!(
                "{:<8} {:>12}  {:>6}  {:>8}  {:>8}",
                label, bitrate, speed, time, fps
            )
        } else {
            format!("{:<8} {:>12}  {:>6}  {:>8}", label, bitrate, speed, time)
        };
        truncate_cell(&line, NETWORK_PANEL_CONTENT_WIDTH)
    }

    fn rx_graph_row(label: &str, history: &[f32], scale_kbps: f32) -> String {
        format!(
            "{:<6} ↑{}",
            label,
            mirrored_sparkline(history, NETWORK_GRAPH_WIDTH, scale_kbps, GraphDirection::Up)
        )
    }

    fn zero_axis_row() -> String {
        format!("{:<6} ┼{}", "0", "─".repeat(NETWORK_GRAPH_WIDTH))
    }

    fn tx_graph_row(label: &str, history: &[f32], scale_kbps: f32) -> String {
        format!(
            "{:<6} ↓{}",
            label,
            mirrored_sparkline(
                history,
                NETWORK_GRAPH_WIDTH,
                scale_kbps,
                GraphDirection::Down
            )
        )
    }
}

fn merge_stats_sample(target: &mut FfmpegStatsSample, sample: FfmpegStatsSample) {
    if sample.time.is_some() {
        target.time = sample.time;
        target.stream_time_secs = sample.stream_time_secs;
    }
    if sample.output_size_bytes.is_some() {
        target.output_size_bytes = sample.output_size_bytes;
    }
    if sample.speed.is_some() {
        target.speed = sample.speed;
    }
    if sample.frame.is_some() {
        target.frame = sample.frame;
    }
    if sample.fps.is_some() {
        target.fps = sample.fps;
    }
    if sample.bitrate_kbps.is_some() {
        target.bitrate = sample.bitrate;
        target.bitrate_kbps = sample.bitrate_kbps;
    }
}

fn network_top_border() -> String {
    let title = "─ Network ";
    format!(
        "┌{}{}┐",
        title,
        "─".repeat(NETWORK_PANEL_WIDTH - 2 - title.chars().count())
    )
}

fn network_bottom_border() -> String {
    format!("└{}┘", "─".repeat(NETWORK_PANEL_WIDTH - 2))
}

fn network_content_line(value: &str) -> String {
    format!("│ {} │", truncate_cell(value, NETWORK_PANEL_CONTENT_WIDTH))
}

fn push_history_sample(history: &mut Vec<f32>, value: f32) {
    history.push(value.max(0.0));
    if history.len() > NETWORK_HISTORY_LIMIT {
        history.remove(0);
    }
}

fn snapshot_bitrate_history() -> (Vec<f32>, Vec<f32>) {
    let display = match FFMPEG_STATS_DISPLAY.lock() {
        Ok(display) => display,
        Err(poisoned) => {
            tracing::warn!("检测到 Poisoned 锁，已强制恢复 ffmpeg 统计显示");
            poisoned.into_inner()
        }
    };
    (display.push_history.clone(), display.cache_history.clone())
}

#[derive(Clone, Copy)]
enum GraphDirection {
    Up,
    Down,
}

fn mirrored_sparkline(
    history: &[f32],
    width: usize,
    scale_kbps: f32,
    direction: GraphDirection,
) -> String {
    const UP_BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    const DOWN_BARS: [char; 8] = ['▔', '🮂', '🮃', '▀', '🮄', '🮅', '🮆', '█'];
    if history.is_empty() {
        return " ".repeat(width);
    }

    let bars = match direction {
        GraphDirection::Up => UP_BARS,
        GraphDirection::Down => DOWN_BARS,
    };
    let start = history.len().saturating_sub(width);
    let mut output = String::with_capacity(width);
    for _ in 0..width.saturating_sub(history.len() - start) {
        output.push(' ');
    }
    for value in &history[start..] {
        if *value <= 0.0 {
            output.push(' ');
            continue;
        }
        let ratio = if scale_kbps > 0.0 {
            (value / scale_kbps).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let index = (ratio * (bars.len() - 1) as f32).round() as usize;
        output.push(bars[index]);
    }
    output
}

fn format_network_rate(kbps: f32) -> String {
    if kbps >= 1000.0 {
        format!("{:.2} Mb/s", kbps / 1000.0)
    } else {
        format!("{:.0} Kb/s", kbps)
    }
}

fn format_stream_time(secs: u32) -> String {
    format!(
        "{:02}:{:02}:{:02}",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

fn format_fps_label(fps: f32) -> String {
    if fps >= 100.0 {
        format!("{:.0} fps", fps)
    } else {
        format!("{:.1} fps", fps)
    }
}

fn truncate_cell(value: &str, width: usize) -> String {
    let mut text: String = value.chars().take(width).collect();
    while text.chars().count() < width {
        text.push(' ');
    }
    text
}

fn reset_stats_display() {
    if let Ok(mut display) = FFMPEG_STATS_DISPLAY.lock() {
        display.reset();
    }
}

pub fn clear_ffmpeg_stats_display() {
    if let Ok(mut display) = FFMPEG_STATS_DISPLAY.lock() {
        display.clear_rendered();
    }
}

fn update_stats_display(role: FfmpegStatsRole, sample: FfmpegStatsSample) {
    if let Ok(mut display) = FFMPEG_STATS_DISPLAY.lock() {
        display.update(role, sample);
    }
}

fn update_cache_bitrate_display(bitrate_kbps: f32) {
    if let Ok(mut display) = FFMPEG_STATS_DISPLAY.lock() {
        display.update_cache_bitrate(bitrate_kbps);
    }
}

fn now_millis() -> u64 {
    unix_time_millis_from(std::time::SystemTime::now())
}

fn unix_time_millis_from(time: std::time::SystemTime) -> u64 {
    time.duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

/// The bitrate, total-bytes and last-sample atomics behind one ffmpeg role.
/// Cache and push counters are separate so a cache pass never pollutes the
/// pushed bitrate the operator sees.
fn stats_cell(
    role: FfmpegStatsRole,
) -> (&'static AtomicU32, &'static AtomicU64, &'static AtomicU64) {
    match role {
        FfmpegStatsRole::Cache => (
            &FFMPEG_CACHE_BITRATE_KBPS,
            &FFMPEG_CACHE_TOTAL_BYTES,
            &FFMPEG_CACHE_LAST_SAMPLE_MS,
        ),
        FfmpegStatsRole::Push => (
            &FFMPEG_BITRATE_KBPS,
            &FFMPEG_TOTAL_BYTES,
            &FFMPEG_LAST_SAMPLE_MS,
        ),
    }
}

fn update_network_counters(role: FfmpegStatsRole, bitrate_kbps: f32) {
    let now = now_millis();
    let (bitrate, total, last_sample) = stats_cell(role);

    bitrate.store(bitrate_kbps.to_bits(), Ordering::Relaxed);
    let previous = last_sample.swap(now, Ordering::Relaxed);
    if previous == 0 {
        return;
    }

    let elapsed_ms = now.saturating_sub(previous);
    if elapsed_ms == 0 || elapsed_ms > NETWORK_SAMPLE_GAP_LIMIT_MS {
        return;
    }

    let bytes = (bitrate_kbps as f64 * 1000.0 / 8.0 * elapsed_ms as f64 / 1000.0).round();
    if bytes.is_finite() && bytes > 0.0 {
        total.fetch_add(bytes as u64, Ordering::Relaxed);
    }
}

fn update_network_counters_from_total_bytes(
    role: FfmpegStatsRole,
    total_bytes: u64,
) -> Option<f32> {
    let now = now_millis();
    let (bitrate, total, last_sample) = stats_cell(role);

    let previous_bitrate = f32_from_atomic_bits(bitrate);
    let previous_total = total.load(Ordering::Relaxed);
    let previous_sample = last_sample.load(Ordering::Relaxed);
    if previous_total == 0 || previous_sample == 0 {
        total.store(total_bytes, Ordering::Relaxed);
        last_sample.store(now, Ordering::Relaxed);
        return previous_bitrate;
    }

    if total_bytes < previous_total {
        tracing::debug!(
            "Ignoring non-monotonic ffmpeg output size sample: {} < {}",
            total_bytes,
            previous_total
        );
        return previous_bitrate;
    }

    let elapsed_ms = now.saturating_sub(previous_sample);
    if !(NETWORK_MIN_SAMPLE_INTERVAL_MS..=NETWORK_SAMPLE_GAP_LIMIT_MS).contains(&elapsed_ms) {
        total.store(total_bytes, Ordering::Relaxed);
        last_sample.store(now, Ordering::Relaxed);
        return previous_bitrate;
    }

    total.store(total_bytes, Ordering::Relaxed);
    last_sample.store(now, Ordering::Relaxed);

    let delta_bytes = total_bytes - previous_total;
    let kbps = delta_bytes as f32 * 8.0 / elapsed_ms as f32;
    if kbps.is_finite() {
        bitrate.store(kbps.to_bits(), Ordering::Relaxed);
        Some(kbps)
    } else {
        previous_bitrate
    }
}

fn update_network_counters_from_bytes(
    role: FfmpegStatsRole,
    bitrate_kbps: Option<f32>,
    delta_bytes: u64,
) {
    let now = now_millis();
    let (bitrate, total, last_sample) = stats_cell(role);

    if let Some(kbps) = bitrate_kbps {
        bitrate.store(kbps.to_bits(), Ordering::Relaxed);
    }
    if delta_bytes > 0 {
        total.fetch_add(delta_bytes, Ordering::Relaxed);
    }
    last_sample.store(now, Ordering::Relaxed);
}

/// Parse time string (HH:MM:SS.ms) to seconds
fn parse_time_to_seconds(time_str: &str) -> Option<u32> {
    let parts: Vec<&str> = time_str.split(':').collect();
    if parts.len() != 3 {
        return None;
    }

    let hours: u32 = parts[0].parse().ok()?;
    let minutes: u32 = parts[1].parse().ok()?;
    let seconds: f32 = parts[2].parse().ok()?;

    Some(hours * 3600 + minutes * 60 + seconds as u32)
}

fn parse_bitrate_to_kbps(value: &str) -> Option<f32> {
    let trimmed = value.trim();
    if trimmed == "N/A" {
        return None;
    }

    let number: String = trimmed
        .chars()
        .take_while(|ch| ch.is_ascii_digit() || *ch == '.')
        .collect();
    let parsed = number.parse::<f32>().ok()?;
    let unit = trimmed[number.len()..].trim().to_ascii_lowercase();

    if unit.starts_with("mbit") {
        Some(parsed * 1000.0)
    } else if unit.starts_with("bit") {
        Some(parsed / 1000.0)
    } else {
        Some(parsed)
    }
}

fn parse_size_to_bytes(value: &str) -> Option<u64> {
    let trimmed = value.trim();
    if trimmed == "N/A" {
        return None;
    }

    let number: String = trimmed
        .chars()
        .take_while(|ch| ch.is_ascii_digit() || *ch == '.')
        .collect();
    let parsed = number.parse::<f64>().ok()?;
    let unit = trimmed[number.len()..].trim().to_ascii_lowercase();

    let multiplier = if unit.starts_with("gib") {
        1024.0 * 1024.0 * 1024.0
    } else if unit.starts_with("mib") {
        1024.0 * 1024.0
    } else if unit.starts_with("kib") {
        1024.0
    } else if unit.starts_with("gb") {
        1024.0 * 1024.0 * 1024.0
    } else if unit.starts_with("mb") {
        1024.0 * 1024.0
    } else if unit.starts_with("kb") {
        1024.0
    } else {
        1.0
    };

    let bytes = parsed * multiplier;
    if bytes.is_finite() && bytes >= 0.0 {
        Some(bytes.round() as u64)
    } else {
        None
    }
}

fn value_after_key<'a>(parts: &[&'a str], idx: usize, key: &str) -> Option<&'a str> {
    let value = parts.get(idx)?.strip_prefix(key)?;
    if value.is_empty() {
        parts.get(idx + 1).copied()
    } else {
        Some(value)
    }
}

fn extract_ffmpeg_stats(line: &str) -> Option<FfmpegStatsSample> {
    if !line.starts_with("frame=") && !line.contains("fps=") {
        return None;
    }

    let parts: Vec<&str> = line.split_whitespace().collect();
    let mut sample = FfmpegStatsSample::default();

    for (idx, _) in parts.iter().enumerate() {
        if let Some(value) = value_after_key(&parts, idx, "frame=") {
            sample.frame = value.parse::<u64>().ok();
        } else if let Some(value) = value_after_key(&parts, idx, "fps=") {
            sample.fps = value.parse::<f32>().ok();
        } else if let Some(value) = value_after_key(&parts, idx, "size=") {
            sample.output_size_bytes = parse_size_to_bytes(value);
        } else if let Some(value) = value_after_key(&parts, idx, "time=") {
            sample.time = Some(value.to_string());
            sample.stream_time_secs = parse_time_to_seconds(value);
        } else if let Some(value) = value_after_key(&parts, idx, "bitrate=") {
            sample.bitrate = Some(value.to_string());
            sample.bitrate_kbps = parse_bitrate_to_kbps(value);
        } else if let Some(value) = value_after_key(&parts, idx, "speed=") {
            if let Ok(parsed) = value.trim_end_matches('x').parse::<f32>() {
                sample.speed = Some(parsed);
            }
        }
    }

    sample.time.as_ref()?;
    Some(sample)
}

fn create_hls_cache_dir() -> std::io::Result<PathBuf> {
    let now_ms = now_millis();
    let cache_dir = std::env::temp_dir().join(format!(
        "bilistream-hls-cache-{}-{}",
        std::process::id(),
        now_ms
    ));
    std::fs::create_dir_all(&cache_dir)?;
    Ok(cache_dir)
}

struct CacheFileSize {
    size: u64,
    seen_generation: u64,
}

struct CacheByteTracker {
    cache_dir: PathBuf,
    file_sizes: HashMap<PathBuf, CacheFileSize>,
    scan_generation: u64,
    last_sample_ms: Option<u64>,
    samples: VecDeque<(u64, u64)>,
}

impl CacheByteTracker {
    fn new(cache_dir: PathBuf) -> Self {
        Self {
            cache_dir,
            file_sizes: HashMap::new(),
            scan_generation: 0,
            last_sample_ms: None,
            samples: VecDeque::new(),
        }
    }

    fn record_file_size(&mut self, path: PathBuf, size: u64, generation: u64) -> u64 {
        let cached = self.file_sizes.entry(path).or_insert(CacheFileSize {
            size: 0,
            seen_generation: generation,
        });
        let delta = size.saturating_sub(cached.size);
        cached.size = size;
        cached.seen_generation = generation;
        delta
    }

    fn prune_unseen_files(&mut self, generation: u64) {
        self.file_sizes
            .retain(|_, cached| cached.seen_generation == generation);
    }

    fn resume_existing(&mut self) -> bool {
        // Existing cache bytes already contributed to the preserved counters.
        // Seed only the per-file baseline; the restart gap has no rate sample.
        let seeded = self.sample().is_some();
        self.samples.clear();
        self.last_sample_ms = None;
        seeded
    }

    fn sample(&mut self) -> Option<(Option<f32>, u64)> {
        let now = now_millis();
        let mut delta_bytes = 0_u64;
        self.scan_generation = match self.scan_generation.checked_add(1) {
            Some(generation) => generation,
            None => {
                self.file_sizes.clear();
                1
            }
        };
        let generation = self.scan_generation;

        let entries = std::fs::read_dir(&self.cache_dir).ok()?;
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if !metadata.is_file() {
                continue;
            }
            let size = metadata.len();
            delta_bytes = delta_bytes.saturating_add(self.record_file_size(path, size, generation));
        }

        self.prune_unseen_files(generation);

        if let Some(last_sample_ms) = self.last_sample_ms {
            if now.saturating_sub(last_sample_ms) > NETWORK_SAMPLE_GAP_LIMIT_MS {
                self.samples.clear();
            }
        }
        self.last_sample_ms = Some(now);
        self.samples.push_back((now, delta_bytes));

        while let Some((sample_ms, _)) = self.samples.front() {
            if now.saturating_sub(*sample_ms) <= CACHE_RATE_WINDOW_MS {
                break;
            }
            self.samples.pop_front();
        }

        let bitrate_kbps = if let Some((window_start_ms, _)) = self.samples.front() {
            let elapsed_ms = now.saturating_sub(*window_start_ms);
            if elapsed_ms > 0 {
                let window_bytes: u64 = self.samples.iter().map(|(_, bytes)| *bytes).sum();
                Some(window_bytes as f32 * 8.0 / elapsed_ms as f32)
            } else {
                None
            }
        } else {
            None
        };

        Some((bitrate_kbps, delta_bytes))
    }
}

fn start_hls_cache_byte_monitor(session: FfmpegSession, cache_dir: PathBuf) -> JoinHandle<()> {
    start_hls_cache_byte_monitor_inner(session, cache_dir, false)
}

fn start_hls_cache_byte_monitor_inner(
    session: FfmpegSession,
    cache_dir: PathBuf,
    resumed: bool,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut tracker = CacheByteTracker::new(cache_dir.clone());
        let mut seed_existing = resumed;
        let mut interval = tokio::time::interval(tokio::time::Duration::from_millis(
            CACHE_BYTE_SAMPLE_INTERVAL_MS,
        ));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            interval.tick().await;
            let Ok((next_tracker, sample, retry_seed)) = tokio::task::spawn_blocking(move || {
                if seed_existing {
                    let seeded = tracker.resume_existing();
                    return (tracker, None, !seeded);
                }
                let sample = tracker.sample();
                (tracker, sample, false)
            })
            .await
            else {
                break;
            };
            seed_existing = retry_seed;
            tracker = next_tracker;
            let mut supervisor = FFMPEG_SUPERVISOR.lock().await;
            if matching_process(&mut supervisor, session).is_none() {
                break;
            }
            let Some((bitrate_kbps, delta_bytes)) = sample else {
                continue;
            };
            update_network_counters_from_bytes(FfmpegStatsRole::Cache, bitrate_kbps, delta_bytes);
            if let Some(kbps) = bitrate_kbps {
                update_cache_bitrate_display(kbps);
            }
        }
    })
}

const STDERR_LINE_LIMIT: usize = 64 * 1024;
const STDERR_DIAGNOSTIC_CLASSES: usize = 16;
const STDERR_REPEAT_INTERVAL: Duration = Duration::from_secs(300);

/// Keep bytes until a delimiter so reads cannot split a UTF-8 character. Once
/// full, discard through the delimiter: a credential tail is never a new line.
#[derive(Default)]
struct StderrLines {
    bytes: Vec<u8>,
    truncated: bool,
}

impl StderrLines {
    fn push(&mut self, chunk: &[u8], mut line: impl FnMut(&[u8], bool)) {
        for &byte in chunk {
            if matches!(byte, b'\r' | b'\n') {
                self.finish(&mut line);
            } else if self.bytes.len() < STDERR_LINE_LIMIT {
                self.bytes.push(byte);
            } else {
                self.truncated = true;
            }
        }
    }

    fn finish(&mut self, mut line: impl FnMut(&[u8], bool)) {
        if !self.bytes.is_empty() || self.truncated {
            line(&self.bytes, self.truncated);
            self.bytes.clear();
            self.truncated = false;
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DiagnosticLevel {
    Error,
    Warn,
    Debug,
}

fn native_diagnostic_class(lower: &str) -> Option<String> {
    for (needle, class) in [
        ("broken pipe", "broken pipe"),
        ("conversion failed", "conversion failed"),
        ("connection reset", "connection reset"),
        ("connection refused", "connection refused"),
        ("timed out", "timeout"),
        ("invalid data found", "invalid data"),
        ("end of file", "end of file"),
        ("permission denied", "permission denied"),
        ("invalid argument", "invalid argument"),
        ("input/output error", "input/output error"),
        ("no route to host", "no route to host"),
        ("no space left on device", "no space left on device"),
        ("protocol not found", "protocol not found"),
    ] {
        if lower.contains(needle) {
            return Some(class.to_string());
        }
    }
    for prefix in ["http error ", "server returned ", "http/1.1 ", "http/2 "] {
        if let Some((_, rest)) = lower.split_once(prefix) {
            let code: String = rest.chars().take_while(char::is_ascii_digit).collect();
            if code
                .parse::<u16>()
                .is_ok_and(|code| (400..600).contains(&code))
            {
                return Some(format!("HTTP {code}"));
            }
        }
    }
    None
}

struct StderrReporter {
    log: ChildLogContext,
    publishing_observed: bool,
    sensitive_continuation: bool,
    reported: VecDeque<(DiagnosticLevel, String)>,
    suppressed: u64,
    suppressed_level: DiagnosticLevel,
    last_diagnostic: String,
    last_summary: Instant,
    warning_release: Option<WarningRelease>,
}

impl StderrReporter {
    fn new(log: ChildLogContext) -> Self {
        Self {
            last_summary: log.started,
            log,
            publishing_observed: false,
            sensitive_continuation: false,
            reported: VecDeque::new(),
            suppressed: 0,
            suppressed_level: DiagnosticLevel::Warn,
            last_diagnostic: String::new(),
            warning_release: None,
        }
    }

    fn diagnostic(&mut self, line: &str, log_level: &str, truncated: bool, now: Instant) {
        let continuation = self.sensitive_continuation;
        self.sensitive_continuation |= truncated || has_sensitive_data(line);
        let lower = line.to_ascii_lowercase();
        let class = native_diagnostic_class(&lower);
        let level = if is_harmless_hls_keepalive_warning(&lower) {
            DiagnosticLevel::Debug
        } else if lower.contains("error") {
            DiagnosticLevel::Error
        } else if lower.contains("warning") {
            DiagnosticLevel::Warn
        } else if class.is_some() {
            DiagnosticLevel::Error
        } else if truncated {
            DiagnosticLevel::Warn
        } else if log_level == "debug" || log_level == "info" {
            DiagnosticLevel::Debug
        } else {
            return;
        };
        let mut diagnostic = if continuation {
            safe_diagnostic_continuation(line)
        } else {
            safe_diagnostic(line)
        };
        if level != DiagnosticLevel::Debug {
            if let (Some(history), Some(class)) = (&self.log.session.identity.history, &class) {
                // Only the allowlisted native class is retained, never the
                // raw stderr line, URL, cookie, or a continuation fragment.
                history.record_diagnostic(class);
            }
        }
        if truncated {
            diagnostic.push_str(" …[原始行超过64 KiB，已截断]");
        }
        if level != DiagnosticLevel::Debug {
            // Keys are bounded, sanitized error classes owned by this child.
            // Never include a moving URL or another session in suppression.
            // A warning must not suppress a later error of the same class.
            let key = (
                level,
                class.unwrap_or_else(|| diagnostic.to_ascii_lowercase()),
            );
            if self.reported.contains(&key) {
                self.suppressed += 1;
                self.last_diagnostic = diagnostic;
                if level == DiagnosticLevel::Error {
                    self.suppressed_level = level;
                }
                if now.duration_since(self.last_summary) >= STDERR_REPEAT_INTERVAL {
                    self.repeat_summary("诊断仍在重复", now);
                }
                return;
            }
            if self.reported.len() == STDERR_DIAGNOSTIC_CLASSES {
                self.reported.pop_front();
            }
            self.reported.push_back(key);
        }
        self.emit(level, &diagnostic, now);
    }

    fn emit(&self, level: DiagnosticLevel, diagnostic: &str, now: Instant) {
        let elapsed = human_duration(now.duration_since(self.log.started).as_secs() as i64);
        match level {
            DiagnosticLevel::Error => {
                tracing::error!("{} {diagnostic}；已运行 {elapsed}", self.log)
            }
            DiagnosticLevel::Warn => tracing::warn!("{} {diagnostic}；已运行 {elapsed}", self.log),
            DiagnosticLevel::Debug => {
                tracing::debug!("{} {diagnostic}；已运行 {elapsed}", self.log)
            }
        }
    }

    fn repeat_summary(&mut self, state: &str, now: Instant) {
        if self.suppressed > 0 {
            self.emit(
                self.suppressed_level,
                &format!(
                    "{state}；已合并 {} 条重复诊断：{}",
                    self.suppressed, self.last_diagnostic
                ),
                now,
            );
            self.suppressed = 0;
            self.suppressed_level = DiagnosticLevel::Warn;
            self.last_summary = now;
        }
    }

    fn observe_publishing(&mut self, positive_push_sample: bool) {
        if positive_push_sample && !self.publishing_observed {
            self.publishing_observed = true;
            tracing::info!("{} 已观察到推流输出", self.log);
        }
    }
}

fn attach_stderr_monitor(
    tasks: &mut SessionTasks,
    stderr: tokio::process::ChildStderr,
    level: String,
    context: ChildLogContext,
) {
    #[cfg(target_os = "linux")]
    if let Ok(reader) = handoff::reader::Reader::new(&stderr, context.clone(), level.clone()) {
        tasks.1.push(reader);
    }
    // Failure to reserve an optional restart descriptor must not interrupt
    // ordinary publishing. Restart admission checks every child's descriptor.
    tasks
        .0
        .push(spawn_ffmpeg_stderr_monitor(stderr, level, context));
}

fn spawn_ffmpeg_stderr_monitor(
    stderr: tokio::process::ChildStderr,
    log_level: String,
    context: ChildLogContext,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        monitor_ffmpeg_stderr(&FFMPEG_SUPERVISOR, stderr, &log_level, context).await;
    })
}

async fn monitor_ffmpeg_stderr(
    supervisor: &ProcessSupervisor,
    stderr: impl tokio::io::AsyncRead + Unpin,
    log_level: &str,
    context: ChildLogContext,
) {
    monitor_ffmpeg_stderr_inner(supervisor, stderr, log_level, context, false).await;
}

async fn monitor_ffmpeg_stderr_inner(
    supervisor: &ProcessSupervisor,
    mut stderr: impl tokio::io::AsyncRead + Unpin,
    log_level: &str,
    context: ChildLogContext,
    mut discard_partial: bool,
) {
    use tokio::io::AsyncReadExt;

    let session = context.session.session;
    let mut reporter = StderrReporter::new(context);
    reporter.sensitive_continuation = discard_partial;
    let mut buffer = vec![0u8; 8192];
    let mut lines = StderrLines::default();
    loop {
        let read = stderr.read(&mut buffer).await;
        let mut process = supervisor.lock().await;
        if matching_process(&mut process, session).is_none() {
            break;
        }
        let mut handle = |bytes: &[u8], truncated| {
            handle_ffmpeg_stderr_line(
                &String::from_utf8_lossy(bytes),
                log_level,
                &mut reporter,
                truncated,
            );
        };
        match read {
            Ok(0) | Err(_) => {
                // Only an owned reader reaching EOF/error flushes. Drop/abort
                // deliberately has no flush and never waits for a shutdown tail.
                lines.finish(&mut handle);
                if let Err(error) = read {
                    tracing::warn!(
                        "{} 读取诊断失败；{}",
                        reporter.log,
                        safe_diagnostic(&error.to_string())
                    );
                }
                reporter.repeat_summary("诊断读取结束", Instant::now());
                drop(process);
                if let Some(release) = reporter.warning_release.take() {
                    release.log();
                }
                break;
            }
            Ok(n) => {
                let mut bytes = &buffer[..n];
                if discard_partial {
                    if let Some(end) = bytes.iter().position(|byte| matches!(byte, b'\r' | b'\n')) {
                        bytes = &bytes[end + 1..];
                        discard_partial = false;
                    } else {
                        bytes = &[];
                    }
                }
                lines.push(bytes, &mut handle);
            }
        }
        drop(process);
        if let Some(release) = reporter.warning_release.take() {
            release.log();
        }
    }
}

fn handle_ffmpeg_stderr_line(
    line: &str,
    log_level: &str,
    reporter: &mut StderrReporter,
    truncated: bool,
) {
    if line.trim().is_empty() {
        return;
    }

    if let Some(mut sample) = extract_ffmpeg_stats(line) {
        // Only an intact stats record without credential text is a safe new
        // boundary. Stats and a wrapped/truncated diagnostic can share a line.
        // Preserve all progress updates even when its diagnostic tail is unsafe.
        reporter.sensitive_continuation = truncated || has_sensitive_data(line);
        let stats_role = reporter.log.role.stats_role();
        #[cfg(target_os = "linux")]
        if matches!(stats_role, Some(FfmpegStatsRole::Push))
            && !truncated
            && !has_sensitive_data(line)
        {
            PUSH_STATS_SEQUENCE.fetch_add(1, Ordering::Release);
        }
        update_progress_time(stats_role);
        if let Some(role) = stats_role {
            if matches!(role, FfmpegStatsRole::Cache) {
                sample.bitrate = None;
                sample.bitrate_kbps = None;
            } else if let Some(output_size_bytes) = sample.output_size_bytes {
                if let Some(kbps) =
                    update_network_counters_from_total_bytes(role, output_size_bytes)
                {
                    sample.bitrate = Some(format_network_rate(kbps));
                    sample.bitrate_kbps = Some(kbps);
                }
            } else if let Some(bitrate_kbps) = sample.bitrate_kbps {
                update_network_counters(role, bitrate_kbps);
            }
            match role {
                FfmpegStatsRole::Cache => {
                    if let Some(speed) = sample.speed {
                        FFMPEG_CACHE_SPEED.store(speed.to_bits(), Ordering::Relaxed);
                    }
                    if let Some(stream_time) = sample.stream_time_secs {
                        FFMPEG_CACHE_TIME_SECS.store(stream_time, Ordering::Relaxed);
                    }
                }
                FfmpegStatsRole::Push => {
                    if let Some(frame) = sample.frame {
                        FFMPEG_PUSH_FRAME.store(frame, Ordering::Relaxed);
                    }
                    if let Some(fps) = sample.fps.filter(|fps| fps.is_finite()) {
                        FFMPEG_PUSH_FPS.store(fps.to_bits(), Ordering::Relaxed);
                    }
                    if let Some(speed) = sample.speed {
                        FFMPEG_SPEED.store(speed.to_bits(), Ordering::Relaxed);
                        update_speed_tracking(speed);
                    }
                    if let Some(stream_time) = sample.stream_time_secs {
                        update_stream_time(stream_time);
                    }
                }
            }
            let positive_push_sample = matches!(role, FfmpegStatsRole::Push)
                && (sample.bitrate_kbps.is_some_and(|value| value > 0.0)
                    || sample.speed.is_some_and(|value| value > 0.0));
            update_stats_display(role, sample);
            reporter.observe_publishing(positive_push_sample);
            if positive_push_sample {
                let context = &reporter.log.session;
                if let Some(token) = &context.warning_release {
                    if let Some(release) = context
                        .identity
                        .warnings
                        .observe_push(context.session.id(), token)
                    {
                        reporter.warning_release = Some(release);
                    }
                }
            }
        }
    } else {
        reporter.diagnostic(line, log_level, truncated, Instant::now());
    }
}

/// Input options for remote live HLS (YouTube/Twitch CDN).
///
/// Segment URLs often rotate across different hosts; reusing HTTP connections
/// then triggers "keepalive request failed" / "Cannot reuse HTTP connection"
/// warnings (see https://github.com/mpv-player/mpv/issues/8500).
fn disable_remote_hls_keepalive(cmd: &mut Command) {
    cmd.arg("-http_persistent").arg("0");
}

fn is_harmless_hls_keepalive_warning(lower: &str) -> bool {
    lower.contains("keepalive request failed")
        || lower.contains("cannot reuse http connection for different host")
}

fn append_crop_or_copy(cmd: &mut Command, crop: Option<(u32, u32, u32, u32)>) {
    if let Some((width, height, x, y)) = crop {
        tracing::debug!("应用裁剪滤镜：{}:{}:{}:{}", width, height, x, y);
        cmd.arg("-vf")
            .arg(format!("crop={}:{}:{}:{}", width, height, x, y))
            .arg("-c:v")
            .arg("libx264")
            .arg("-preset")
            .arg("veryfast")
            .arg("-c:a")
            .arg("copy");
    } else {
        cmd.arg("-c").arg("copy");
    }
}

fn append_flv_output_options(cmd: &mut Command) {
    cmd.arg("-max_muxing_queue_size")
        .arg("8192")
        .arg("-flvflags")
        .arg("no_duration_filesize")
        .arg("-muxdelay")
        .arg("0")
        .arg("-muxpreload")
        .arg("0")
        .arg("-f")
        .arg("flv");
}

fn reset_ffmpeg_tracking_state() {
    reset_stats_display();
    update_progress_time(None);
    LAST_PUSH_PROGRESS_TIME.store(0, Ordering::Relaxed);
    LAST_CACHE_PROGRESS_TIME.store(0, Ordering::Relaxed);
    FFMPEG_PUSH_ACTIVE.store(false, Ordering::Relaxed);
    FFMPEG_PUSH_STARTED_AT.store(0, Ordering::Relaxed);
    LAST_STREAM_TIME.store(0, Ordering::Relaxed);
    FFMPEG_CACHE_TIME_SECS.store(0, Ordering::Relaxed);
    LAST_STREAM_TIME_UPDATE.store(0, Ordering::Relaxed);
    FFMPEG_SPEED.store(0, Ordering::Relaxed);
    FFMPEG_CACHE_SPEED.store(0, Ordering::Relaxed);
    FFMPEG_BITRATE_KBPS.store(0, Ordering::Relaxed);
    FFMPEG_CACHE_BITRATE_KBPS.store(0, Ordering::Relaxed);
    FFMPEG_PUSH_FPS.store(OPTIONAL_F32_NONE_BITS, Ordering::Relaxed);
    FFMPEG_TOTAL_BYTES.store(0, Ordering::Relaxed);
    FFMPEG_CACHE_TOTAL_BYTES.store(0, Ordering::Relaxed);
    FFMPEG_PUSH_FRAME.store(OPTIONAL_U64_NONE, Ordering::Relaxed);
    FFMPEG_LAST_SAMPLE_MS.store(0, Ordering::Relaxed);
    FFMPEG_CACHE_LAST_SAMPLE_MS.store(0, Ordering::Relaxed);
    LOW_SPEED_SINCE.store(0, Ordering::Relaxed);
    NETWORK_IDLE_SINCE.store(0, Ordering::Relaxed);
}

fn start_ffmpeg_timeout_monitor(session: FfmpegSession, timeout_secs: u64) -> JoinHandle<()> {
    tokio::spawn(monitor_ffmpeg_timeout(session, timeout_secs))
}

async fn spawn_direct_ffmpeg(supervisor: &mut Option<FfmpegProcess>, request: SpawnRequest) {
    let SpawnRequest {
        rtmp_url_key,
        source,
        proxy,
        log_level,
        crop,
        identity,
        room_id,
    } = request;
    let ffmpeg_cmd = get_ffmpeg_command();

    let session = next_session(&identity);
    let context = SessionLogContext::new(identity, session);
    tracing::debug!("{context} HLS 缓存关闭，准备直接推流");
    let mut tasks = SessionTasks::default();
    let ingest_spawned = match &source {
        FfmpegSource::Piped(piped) => {
            spawn_piped_ingest(piped, &log_level, &context, &mut tasks).await
        }
        FfmpegSource::HlsUrl(_) => None,
    };
    if matches!(source, FfmpegSource::Piped(_)) && ingest_spawned.is_none() {
        return;
    }
    let (ingest_child, ingest_stdout) = match ingest_spawned {
        Some((child, stdout)) => (Some(child), Some(stdout)),
        None => (None, None),
    };

    let mut cmd = Command::new(&ffmpeg_cmd);
    configure_tokio_no_window(&mut cmd);

    cmd.arg("-nostdin")
        .arg("-stats")
        .arg("-loglevel")
        .arg(&log_level);
    append_source_input(&mut cmd, &source, proxy.as_deref(), true);

    append_crop_or_copy(&mut cmd, crop);

    append_flv_output_options(&mut cmd);
    cmd.arg(rtmp_url_key)
        .kill_on_drop(true)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    if let Some(stdout) = ingest_stdout {
        if !pipe_ingest_stdout(&mut cmd, stdout, &context) {
            if let Some(mut ingest) = ingest_child {
                kill_child_tree(&mut ingest).await;
            }
            return;
        }
    }

    if context
        .identity
        .warnings
        .snapshot()
        .holds(&context.identity.source)
    {
        if let Some(mut ingest) = ingest_child {
            kill_child_tree(&mut ingest).await;
        }
        return;
    }
    match FFMPEG_SUPERVISOR.spawn(&mut cmd) {
        Ok(mut child) => {
            let pid = child.id();
            let log = ChildLogContext::new(&context, ChildRole::Ffmpeg(FfmpegStatsRole::Push), pid);
            log.started();

            if let Some(pid_value) = pid {
                set_high_priority(pid_value);
            }

            reset_ffmpeg_tracking_state();
            FFMPEG_HLS_CACHE_ACTIVE.store(false, Ordering::Relaxed);
            mark_push_process_started();

            if let Some(stderr) = child.stderr.take() {
                attach_stderr_monitor(&mut tasks, stderr, log_level, log.clone());
            }

            let process = FfmpegProcess {
                session,
                log: context.clone(),
                tasks,
                children: vec![FfmpegChild {
                    child: child.into(),
                    log,
                }],
                ingest: ingest_child,
                pid,
                cache_dir: None,
                capture: frame::Launch { room_id, crop },
                _warning_owner: Some(context.own_source()),
                #[cfg(target_os = "linux")]
                restart_guardian: None,
            };
            *supervisor = Some(process);

            if let Some(process) = supervisor.as_mut() {
                process.tasks.0.push(start_ffmpeg_timeout_monitor(
                    session,
                    STARTUP_NO_STATS_TIMEOUT_SECS,
                ));
            }
        }
        Err(e) => {
            tracing::error!(
                "{context} 推流进程启动失败；{}",
                safe_diagnostic(&e.to_string())
            );
            if let Some(mut ingest) = ingest_child {
                kill_child_tree(&mut ingest).await;
            }
        }
    }
}

async fn spawn_cached_ffmpeg(
    supervisor: &mut Option<FfmpegProcess>,
    request: SpawnRequest,
    latency_secs: u64,
) {
    let SpawnRequest {
        rtmp_url_key,
        source,
        proxy,
        log_level,
        crop,
        identity,
        room_id,
    } = request;
    let cache_dir = match create_hls_cache_dir() {
        Ok(path) => path,
        Err(e) => {
            tracing::error!(
                "{identity} 缓存目录创建失败；{}",
                safe_diagnostic(&e.to_string())
            );
            return;
        }
    };
    let playlist_path = cache_dir.join("index.m3u8");
    let segment_pattern = cache_dir.join("segment_%06d.ts");
    let ffmpeg_cmd = get_ffmpeg_command();

    let session = next_session(&identity);
    let context = SessionLogContext::new(identity, session);
    tracing::debug!(
        "{context} HLS 缓存启用；目标延迟={}",
        human_duration(latency_secs as i64)
    );
    let mut tasks = SessionTasks::default();
    let ingest_spawned = match &source {
        FfmpegSource::Piped(piped) => {
            spawn_piped_ingest(piped, &log_level, &context, &mut tasks).await
        }
        FfmpegSource::HlsUrl(_) => None,
    };
    if matches!(source, FfmpegSource::Piped(_)) && ingest_spawned.is_none() {
        return;
    }
    let (ingest_child, ingest_stdout) = match ingest_spawned {
        Some((child, stdout)) => (Some(child), Some(stdout)),
        None => (None, None),
    };

    let mut cache_cmd = Command::new(&ffmpeg_cmd);
    configure_tokio_no_window(&mut cache_cmd);

    cache_cmd
        .arg("-nostdin")
        .arg("-stats")
        .arg("-loglevel")
        .arg("warning")
        .arg("-rtbufsize")
        .arg("100M");
    append_source_input(&mut cache_cmd, &source, proxy.as_deref(), false);
    cache_cmd
        .arg("-c")
        .arg("copy")
        .arg("-f")
        .arg("hls")
        .arg("-hls_time")
        .arg(HLS_CACHE_SEGMENT_SECS.to_string())
        .arg("-hls_list_size")
        .arg(HLS_CACHE_LIST_SIZE.to_string())
        .arg("-hls_delete_threshold")
        .arg("10")
        .arg("-hls_flags")
        .arg("delete_segments+append_list+omit_endlist")
        .arg("-hls_segment_filename")
        .arg(segment_pattern)
        .arg(&playlist_path);

    cache_cmd
        .kill_on_drop(true)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    if let Some(stdout) = ingest_stdout {
        if !pipe_ingest_stdout(&mut cache_cmd, stdout, &context) {
            if let Some(mut ingest) = ingest_child {
                kill_child_tree(&mut ingest).await;
            }
            return;
        }
    }

    if context
        .identity
        .warnings
        .snapshot()
        .holds(&context.identity.source)
    {
        if let Some(mut ingest) = ingest_child {
            kill_child_tree(&mut ingest).await;
        }
        let _ = tokio::fs::remove_dir_all(&cache_dir).await;
        return;
    }
    match FFMPEG_SUPERVISOR.spawn(&mut cache_cmd) {
        Ok(mut cache_child) => {
            let cache_pid = cache_child.id();
            let log = ChildLogContext::new(
                &context,
                ChildRole::Ffmpeg(FfmpegStatsRole::Cache),
                cache_pid,
            );
            log.started();

            if let Some(pid_value) = cache_pid {
                set_high_priority(pid_value);
            }

            reset_ffmpeg_tracking_state();
            FFMPEG_HLS_CACHE_ACTIVE.store(true, Ordering::Relaxed);
            tasks
                .0
                .push(start_hls_cache_byte_monitor(session, cache_dir.clone()));

            if let Some(stderr) = cache_child.stderr.take() {
                attach_stderr_monitor(&mut tasks, stderr, log_level.clone(), log.clone());
            }

            let process = FfmpegProcess {
                session,
                log: context.clone(),
                tasks,
                children: vec![FfmpegChild {
                    child: cache_child.into(),
                    log,
                }],
                ingest: ingest_child,
                pid: cache_pid,
                cache_dir: Some(cache_dir.clone()),
                capture: frame::Launch { room_id, crop },
                _warning_owner: Some(context.own_source()),
                #[cfg(target_os = "linux")]
                restart_guardian: None,
            };
            *supervisor = Some(process);

            let reader_playlist_path = playlist_path.clone();
            let reader_ffmpeg_cmd = ffmpeg_cmd.clone();
            let reader_log_level = log_level.clone();
            let reader_crop = crop;
            let reader_rtmp_url_key = rtmp_url_key.clone();
            let reader_context = context.clone();
            let reader_task = tokio::spawn(async move {
                tokio::time::sleep(tokio::time::Duration::from_secs(latency_secs)).await;

                let mut waited_ms = 0;
                let wait_limit_ms = CACHE_PLAYLIST_WAIT_SECS * 1000;
                while tokio::fs::metadata(&reader_playlist_path).await.is_err()
                    && waited_ms < wait_limit_ms
                {
                    tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
                    waited_ms += 500;
                }

                if tokio::fs::metadata(&reader_playlist_path).await.is_err() {
                    tracing::error!(
                        "{reader_context} 缓存预缓冲失败（等待 {} 仍无播放列表）；准备停止会话",
                        human_duration((latency_secs + CACHE_PLAYLIST_WAIT_SECS) as i64)
                    );
                    stop_ffmpeg_session_for(session, FfmpegStopReason::StartupFailed).await;
                    return;
                }

                let mut reader_cmd = Command::new(reader_ffmpeg_cmd);
                configure_tokio_no_window(&mut reader_cmd);

                reader_cmd
                    .arg("-nostdin")
                    .arg("-stats")
                    .arg("-loglevel")
                    .arg(&reader_log_level)
                    .arg("-re")
                    .arg("-fflags")
                    .arg("+genpts")
                    .arg("-live_start_index")
                    .arg("0")
                    .arg("-i")
                    .arg(&reader_playlist_path);

                append_crop_or_copy(&mut reader_cmd, reader_crop);

                append_flv_output_options(&mut reader_cmd);
                reader_cmd
                    .arg(reader_rtmp_url_key)
                    .kill_on_drop(true)
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped());

                let mut supervisor = FFMPEG_SUPERVISOR.lock().await;
                if reader_context
                    .identity
                    .warnings
                    .snapshot()
                    .holds(&reader_context.identity.source)
                {
                    drop(supervisor);
                    stop_ffmpeg_session(session).await;
                    return;
                }
                let Some(process) = matching_process(&mut supervisor, session) else {
                    return;
                };
                match FFMPEG_SUPERVISOR.spawn(&mut reader_cmd) {
                    Ok(mut reader_child) => {
                        let reader_pid = reader_child.id();
                        let log = ChildLogContext::new(
                            &reader_context,
                            ChildRole::Ffmpeg(FfmpegStatsRole::Push),
                            reader_pid,
                        );
                        log.started();
                        if let Some(pid_value) = reader_pid {
                            set_high_priority(pid_value);
                        }
                        mark_push_process_started();
                        if let Some(stderr) = reader_child.stderr.take() {
                            attach_stderr_monitor(
                                &mut process.tasks,
                                stderr,
                                reader_log_level,
                                log.clone(),
                            );
                        }

                        process.children.push(FfmpegChild {
                            child: reader_child.into(),
                            log,
                        });
                    }
                    Err(e) => {
                        tracing::error!(
                            "{reader_context} 延迟推流进程启动失败；{}",
                            safe_diagnostic(&e.to_string())
                        );
                        drop(supervisor);
                        stop_ffmpeg_session_for(session, FfmpegStopReason::StartupFailed).await;
                    }
                }
            });

            if let Some(process) = supervisor.as_mut() {
                process.tasks.0.push(reader_task);
                process.tasks.0.push(start_ffmpeg_timeout_monitor(
                    session,
                    cache_startup_timeout_secs(latency_secs),
                ));
            }
        }
        Err(e) => {
            tracing::error!(
                "{context} 缓存进程启动失败；{}",
                safe_diagnostic(&e.to_string())
            );
            if let Some(mut ingest) = ingest_child {
                kill_child_tree(&mut ingest).await;
            }
        }
    }
}

/// Spawns and supervises an ffmpeg process with output monitoring
pub async fn ffmpeg(request: FfmpegRequest) -> Option<FfmpegSession> {
    let generation = stop_restart_generation();
    FFMPEG_SUPERVISOR
        .interruptible(async {
            // Serialize the running check, process spawn, and registration with stops.
            let mut supervisor = FFMPEG_SUPERVISOR.lock().await;
            // Destructured up front: `identity` is needed by the cancellation
            // checks below, and the spawn request is built from the rest.
            let FfmpegRequest {
                rtmp_url,
                rtmp_key,
                source,
                proxy,
                log_level,
                crop,
                cache,
                identity,
                room_id,
            } = request;
            if supervisor.is_some() {
                return None;
            }

            // Recheck cluster execution while holding the same lock as demotion's stop.
            // A task queued on this lock before a handoff must not start afterwards.
            let cfg = match crate::config::load_config()
                .await
                .map_err(|e| e.to_string())
            {
                Ok(cfg) => cfg,
                Err(error) => {
                    tracing::warn!("{identity} 启动已取消；{}", safe_diagnostic(&error));
                    return None;
                }
            };
            if !crate::cluster::local_monitoring_allowed(&cfg) {
                return None;
            }
            if identity.warnings.snapshot().holds(&identity.source) {
                return None;
            }
            if !FFMPEG_SUPERVISOR.admit_launch(&supervisor, generation) {
                return None;
            }
            let latency_secs = cache.latency_secs();
            let spawn = SpawnRequest {
                rtmp_url_key: format!("{rtmp_url}{rtmp_key}"),
                source,
                proxy,
                log_level,
                crop,
                identity,
                room_id,
            };

            if cache.enabled {
                spawn_cached_ffmpeg(&mut supervisor, spawn, latency_secs).await;
            } else {
                spawn_direct_ffmpeg(&mut supervisor, spawn).await;
            }
            supervisor.as_ref().map(|process| process.session)
        })
        .await
        .flatten()
}

/// Wait for the ffmpeg process to exit and return the exit status
/// This function blocks until ffmpeg exits or is killed
pub async fn wait_ffmpeg() -> Option<std::process::ExitStatus> {
    let session = current_ffmpeg_session().await?;
    wait_ffmpeg_session(session).await
}

pub async fn wait_ffmpeg_session(session: FfmpegSession) -> Option<std::process::ExitStatus> {
    // Poll to check if process is still running, allowing stop_ffmpeg to interrupt
    loop {
        let mut supervisor = FFMPEG_SUPERVISOR.lock().await;

        let Some(process) = matching_process(&mut supervisor, session) else {
            // Process was removed (killed by stop_ffmpeg)
            return None;
        };

        match process.try_exit() {
            Ok(Some(status)) => {
                drop(supervisor);
                stop_ffmpeg_session(session).await;
                return Some(status);
            }
            Ok(None) => {}
            Err(_) => {
                drop(supervisor);
                stop_ffmpeg_session(session).await;
                return None;
            }
        }

        // Process is still running, release lock and wait a bit
        drop(supervisor);
        tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
    }
}

/// How long this push has been running, for the stall record's aside: the
/// answer an operator needs is "how much was lost", and the stall window alone
/// does not say whether a five-minute or a five-hour push died.
/// `None` when no push has started (cache-only session) or the clock is skew.
fn push_uptime(now: u32) -> Option<String> {
    let started = FFMPEG_PUSH_STARTED_AT.load(Ordering::Relaxed);
    (started > 0 && now > started).then(|| human_duration(now.saturating_sub(started) as i64))
}

/// One stall record: `停滞（{停滞窗口} {cause}；已推流 {uptime}）：准备终止进程`.
/// The uptime aside is passed in, so this stays a pure function of its
/// arguments and the record reads the same in tests and in production.
fn log_stuck(context: &SessionLogContext, reason: StuckReason, uptime: Option<String>) {
    let uptime = uptime
        .map(|elapsed| format!("；已推流 {elapsed}"))
        .unwrap_or_default();
    match reason {
        StuckReason::NoStats {
            elapsed_secs,
            source,
        } => {
            tracing::error!(
                "{context} {source} 停滞（{} 无 stats 输出{}）：准备终止进程",
                human_duration(elapsed_secs as i64),
                uptime
            );
        }
        StuckReason::StreamTimeFrozen { elapsed_secs } => {
            tracing::error!(
                "{context} 推流停滞（{} 流时间未推进{}）：准备终止进程",
                human_duration(elapsed_secs as i64),
                uptime
            );
        }
        StuckReason::LowSpeed { elapsed_secs } => {
            tracing::error!(
                "{context} 推流停滞（{} 速度低于 {LOW_SPEED_THRESHOLD}{}）：准备终止进程",
                human_duration(elapsed_secs as i64),
                uptime
            );
        }
        StuckReason::IdleDrain { elapsed_secs } => {
            tracing::info!(
                "{context} 推流排空（{} 无数据{}）：准备停止进程",
                human_duration(elapsed_secs as i64),
                uptime
            );
        }
    }
}

/// Background task to monitor ffmpeg timeout and kill if stuck
async fn monitor_ffmpeg_timeout(session: FfmpegSession, timeout_secs: u64) {
    loop {
        let mut supervisor = FFMPEG_SUPERVISOR.lock().await;
        let Some(process) = matching_process(&mut supervisor, session) else {
            // Process exited, stop monitoring
            break;
        };
        let context = process.log.clone();

        let stuck = check_ffmpeg_stuck(timeout_secs);
        drop(supervisor);
        if let Some(reason) = stuck {
            let stop_reason = if matches!(reason, StuckReason::IdleDrain { .. }) {
                FfmpegStopReason::IdleDrain
            } else {
                FfmpegStopReason::Stalled
            };
            if let (Some(history), Some(code)) =
                (&context.identity.history, reason.history_reason())
            {
                history.record_stuck(crate::storage::now(), code);
            }
            log_stuck(&context, reason, push_uptime(unix_time_secs()));
            stop_ffmpeg_session_for(session, stop_reason).await;
            break;
        }

        // Check every 5 seconds
        tokio::time::sleep(tokio::time::Duration::from_secs(5)).await;
    }
}

#[cfg(test)]
pub(crate) mod warning_test_support {
    use super::*;

    pub(crate) fn run(test: impl Future<Output = ()>) {
        super::tests::run_supervisor_test(test);
    }

    pub(crate) struct ReaderFixture {
        supervisor: ProcessSupervisor,
        context: SessionLogContext,
    }

    impl ReaderFixture {
        pub(crate) async fn new(
            session: u64,
            source: BroadcastSource,
            warnings: Arc<WarningTracker>,
        ) -> Self {
            Self::prepared(session, source, warnings, || {}).await
        }

        pub(crate) async fn prepared(
            session: u64,
            source: BroadcastSource,
            warnings: Arc<WarningTracker>,
            before_spawn: impl FnOnce(),
        ) -> Self {
            let mut identity = FfmpegStreamIdentity::new(
                "ca",
                &source.platform,
                &source.channel_name,
                &source.channel_id,
            )
            .with_episode_id(source.episode_id.as_deref());
            identity.warnings = warnings;
            let context = SessionLogContext::new(
                identity,
                FfmpegSession {
                    run: session,
                    ordinal: session,
                },
            );
            before_spawn();
            let supervisor = ProcessSupervisor::default();
            *supervisor.lock().await = Some(FfmpegProcess {
                session: context.session,
                log: context.clone(),
                tasks: SessionTasks::default(),
                children: Vec::new(),
                ingest: None,
                pid: Some(12345),
                cache_dir: None,
                capture: frame::Launch::default(),
                _warning_owner: Some(context.own_source()),
                #[cfg(target_os = "linux")]
                restart_guardian: None,
            });
            Self {
                supervisor,
                context,
            }
        }

        pub(crate) fn started(&self, push: bool) {
            self.child(push).started();
        }

        fn child(&self, push: bool) -> ChildLogContext {
            ChildLogContext::new(
                &self.context,
                ChildRole::Ffmpeg(if push {
                    FfmpegStatsRole::Push
                } else {
                    FfmpegStatsRole::Cache
                }),
                Some(12345),
            )
        }

        pub(crate) async fn feed(&self, push: bool, bytes: &[u8]) {
            monitor_ffmpeg_stderr(
                &self.supervisor,
                std::io::Cursor::new(bytes),
                "warning",
                self.child(push),
            )
            .await;
        }

        pub(crate) async fn finish(&self) {
            *self.supervisor.lock().await = None;
            reset_stopped_tracking_state();
        }
    }
}

pub fn set_high_priority(pid: u32) {
    #[cfg(target_os = "linux")]
    {
        let status = std::process::Command::new("renice")
            .arg("-n")
            .arg("-10")
            .arg("-p")
            .arg(pid.to_string())
            .output();

        match status {
            Ok(output) if output.status.success() => {}
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                tracing::warn!("设置进程优先级失败：{}", stderr.trim());
                tracing::info!("提示：使用 sudo 运行，或设置 CAP_SYS_NICE 能力以获得更好性能");
            }
            Err(e) => {
                tracing::warn!("无法设置进程优先级：{}", e);
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        let status = std::process::Command::new("wmic")
            .arg("process")
            .arg("where")
            .arg(format!("ProcessId={}", pid))
            .arg("CALL")
            .arg("setpriority")
            .arg("128")
            .output();

        match status {
            Ok(output) if output.status.success() => {}
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                tracing::warn!("设置进程优先级失败：{}", stderr.trim());
            }
            Err(e) => {
                tracing::warn!("无法设置进程优先级：{}", e);
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        let status = std::process::Command::new("renice")
            .arg("-n")
            .arg("-10")
            .arg("-p")
            .arg(pid.to_string())
            .output();

        match status {
            Ok(output) if output.status.success() => {}
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                tracing::warn!("设置进程优先级失败：{}", stderr.trim());
                tracing::info!("提示：使用 sudo 运行以获得更好性能");
            }
            Err(e) => {
                tracing::warn!("无法设置进程优先级：{}", e);
            }
        }
    }
}

#[cfg(test)]
mod tests;
