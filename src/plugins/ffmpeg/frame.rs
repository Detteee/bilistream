//! Finite read-only samples of the currently registered relay cache.
//!
//! Paths stay private. The holder owns observation freshness; this layer only
//! proves session identity, completed segment progression and bounded pixels.
//! An admitted owner outlives its caller and settles files/children before exec.

use super::{BroadcastSource, FfmpegSession, FFMPEG_SUPERVISOR};
use std::future::Future;
use std::io::{self, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::{oneshot, watch, Notify, OwnedSemaphorePermit};
use tokio::time::Instant;

use crate::plugins::subprocess::{
    command_output_cancellable, configure_no_window, executable_command,
};

pub(crate) const MAX_JPEG_BYTES: usize = 256 * 1024;
pub(crate) const MAX_SIDE: u32 = 960;
const MAX_PLAYLIST_BYTES: u64 = 128 * 1024;
const MAX_SEGMENT_BYTES: u64 = 32 * 1024 * 1024;
const MAX_SEGMENT_SECONDS: f64 = 10.0;
const COPY_BLOCK: usize = 64 * 1024;
const CAPTURE_LIMIT: Duration = Duration::from_secs(8);

type Current = Arc<dyn Fn() -> bool + Send + Sync>;

/// Captured with the actual publisher launch, including known absence of crop.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Launch {
    pub room_id: u64,
    pub crop: Option<(u32, u32, u32, u32)>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FrameCursor {
    pub boot_id: String,
    pub session: FfmpegSession,
    pub room_id: u64,
    pub crop: Option<(u32, u32, u32, u32)>,
    pub sequence: u64,
    pub discontinuity: u64,
}

impl FrameCursor {
    pub(crate) fn same_generation(&self, other: &Self) -> bool {
        self.boot_id == other.boot_id
            && self.session == other.session
            && self.room_id == other.room_id
            && self.crop == other.crop
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FrameOrigin {
    pub node_id: String,
    pub source: BroadcastSource,
}

pub(crate) struct CaptureRequest {
    pub room_id: u64,
    pub known: Option<FrameCursor>,
    /// The existing caller's shared image limit, not a second image budget.
    pub max_pixels: u64,
}

pub(crate) struct CapturedFrame {
    pub cursor: FrameCursor,
    pub origin: FrameOrigin,
    pub jpeg: Vec<u8>,
    pub sampled_at_ms: u64,
    pub width: u32,
    pub height: u32,
}

pub(crate) enum Capture {
    Warming(FrameCursor),
    Unchanged(FrameCursor),
    Ready(CapturedFrame),
}

struct Ticket {
    cursor: FrameCursor,
    origin: FrameOrigin,
    directory: PathBuf,
    stop_generation: u64,
}

#[derive(Default)]
struct GateState {
    paused: bool,
    running: Option<watch::Sender<bool>>,
}

#[derive(Default)]
struct Gate {
    state: Mutex<GateState>,
    settled: Notify,
}

static CAPTURES: LazyLock<Gate> = LazyLock::new(Gate::default);

struct Flight;

impl Drop for Flight {
    fn drop(&mut self) {
        CAPTURES
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .running = None;
        CAPTURES.settled.notify_waiters();
    }
}

fn admit() -> io::Result<(Flight, watch::Receiver<bool>)> {
    let mut state = CAPTURES.state.lock().unwrap_or_else(|e| e.into_inner());
    if state.paused || state.running.is_some() {
        return Err(busy());
    }
    let (cancel, signal) = watch::channel(false);
    state.running = Some(cancel);
    Ok((Flight, signal))
}

/// Prevent new helpers and settle the existing one before same-PID exec.
/// Dropping this guard after any failed/cancelled preparation reopens admission.
#[cfg(target_os = "linux")]
pub(crate) struct RestartPause;

#[cfg(target_os = "linux")]
impl Drop for RestartPause {
    fn drop(&mut self) {
        CAPTURES
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .paused = false;
    }
}

#[cfg(target_os = "linux")]
pub(crate) async fn pause_for_restart(deadline: Instant) -> io::Result<RestartPause> {
    {
        let mut state = CAPTURES.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.paused {
            return Err(busy());
        }
        state.paused = true;
        if let Some(cancel) = &state.running {
            cancel.send_replace(true);
        }
    }
    let pause = RestartPause;
    loop {
        let notified = CAPTURES.settled.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if CAPTURES
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .running
            .is_none()
        {
            return Ok(pause);
        }
        tokio::time::timeout_at(deadline, notified)
            .await
            .map_err(|_| timed_out())?;
    }
}

fn paused() -> bool {
    CAPTURES
        .state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .paused
}

fn active_process(
    room_id: u64,
) -> io::Result<tokio::sync::MutexGuard<'static, Option<super::FfmpegProcess>>> {
    if room_id == 0
        || paused()
        || *FFMPEG_SUPERVISOR.fencing.borrow()
        || super::MANUAL_STOP.load(Ordering::Relaxed)
        || super::MANUAL_RESTART.load(Ordering::Relaxed)
    {
        return Err(unavailable());
    }
    let registry = FFMPEG_SUPERVISOR.process.try_lock().map_err(|_| busy())?;
    let process = registry.as_ref().ok_or_else(unavailable)?;
    if process.capture.room_id != room_id
        || process.tasks.0.is_empty()
        || !super::FFMPEG_PUSH_ACTIVE.load(Ordering::Relaxed)
        || super::LAST_PUSH_PROGRESS_TIME.load(Ordering::Relaxed) == 0
    {
        return Err(unavailable());
    }
    #[cfg(target_os = "linux")]
    if process.restart_guardian.is_some() {
        return Err(unavailable());
    }
    Ok(registry)
}

fn ticket(room_id: u64) -> io::Result<Ticket> {
    let registry = active_process(room_id)?;
    let process = registry.as_ref().ok_or_else(unavailable)?;
    Ok(Ticket {
        cursor: FrameCursor {
            boot_id: crate::runtime::restart::status().boot_id,
            session: process.session,
            room_id,
            crop: process.capture.crop,
            sequence: 0,
            discontinuity: 0,
        },
        origin: FrameOrigin {
            node_id: process.log.identity.node.clone(),
            source: process.log.identity.source.clone(),
        },
        directory: process.cache_dir.clone().ok_or_else(unavailable)?,
        stop_generation: super::stop_restart_generation(),
    })
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RelayIdentity {
    boot_id: String,
    session: FfmpegSession,
    room_id: u64,
    stop_generation: u64,
    pub source: BroadcastSource,
}

pub(crate) fn relay_identity(room_id: u64) -> Option<RelayIdentity> {
    let registry = active_process(room_id).ok()?;
    let process = registry.as_ref()?;
    let progress = super::LAST_PUSH_PROGRESS_TIME.load(Ordering::Relaxed);
    if super::unix_time_secs().checked_sub(progress)? > super::STARTUP_NO_STATS_TIMEOUT_SECS as u32
        || ![
            super::f32_from_atomic_bits(&super::FFMPEG_BITRATE_KBPS),
            super::f32_from_atomic_bits(&super::FFMPEG_SPEED),
        ]
        .iter()
        .any(|value| value.is_some_and(|value| value > 0.0))
    {
        return None;
    }
    Some(RelayIdentity {
        boot_id: crate::runtime::restart::status().boot_id,
        session: process.session,
        room_id,
        stop_generation: super::stop_restart_generation(),
        source: process.log.identity.source.clone(),
    })
}

/// Nonwaiting local check; busy media ownership conservatively rejects a frame.
pub(crate) fn is_current(cursor: &FrameCursor) -> bool {
    if paused()
        || *FFMPEG_SUPERVISOR.fencing.borrow()
        || super::MANUAL_STOP.load(Ordering::Relaxed)
        || super::MANUAL_RESTART.load(Ordering::Relaxed)
        || cursor.boot_id != crate::runtime::restart::status().boot_id
    {
        return false;
    }
    let Ok(registry) = FFMPEG_SUPERVISOR.process.try_lock() else {
        return false;
    };
    let Some(process) = registry.as_ref() else {
        return false;
    };
    #[cfg(target_os = "linux")]
    if process.restart_guardian.is_some() {
        return false;
    }
    process.session == cursor.session
        && process.capture.room_id == cursor.room_id
        && process.capture.crop == cursor.crop
        && process.cache_dir.is_some()
        && !process.tasks.0.is_empty()
        && super::FFMPEG_PUSH_ACTIVE.load(Ordering::Relaxed)
}

pub(crate) fn relay_identity_current(identity: &RelayIdentity) -> bool {
    relay_identity(identity.room_id).is_some_and(|current| current == *identity)
}

fn ticket_current(ticket: &Ticket) -> bool {
    super::stop_restart_generation() == ticket.stop_generation && is_current(&ticket.cursor)
}

/// The worker owns permit/input/child until cleanup; a dropped waiter closes its
/// cancellation channel but cannot drop that owner halfway through a file write.
pub(crate) async fn capture(
    request: CaptureRequest,
    deadline: Instant,
    current: Current,
    cancelled: impl Future<Output = ()> + Send,
    permit: OwnedSemaphorePermit,
) -> io::Result<Capture> {
    if !current() || deadline <= Instant::now() || request.max_pixels == 0 {
        return Err(interrupted());
    }
    let (flight, restart) = admit()?;
    let (cancel, caller) = oneshot::channel::<()>();
    let (sender, mut result) = oneshot::channel();
    tokio::spawn(async move {
        let outcome = capture_owned(
            request,
            deadline.min(Instant::now() + CAPTURE_LIMIT),
            current,
            Cancellation { caller, restart },
        )
        .await;
        // The owned future has already settled all files and subprocesses.
        drop(permit);
        drop(flight);
        let _ = sender.send(outcome);
    });
    tokio::pin!(cancelled);
    tokio::select! {
        biased;
        _ = &mut cancelled => {
            drop(cancel);
            let _ = result.await;
            Err(interrupted())
        }
        outcome = &mut result => {
            drop(cancel);
            outcome.map_err(|_| io::Error::other("画面采集已结束"))?
        }
    }
}

struct Cancellation {
    caller: oneshot::Receiver<()>,
    restart: watch::Receiver<bool>,
}

impl Cancellation {
    async fn wait(&mut self, current: &Current) {
        loop {
            if *self.restart.borrow() || !current() {
                return;
            }
            tokio::select! {
                biased;
                _ = &mut self.caller => return,
                _ = self.restart.changed() => {},
                _ = tokio::time::sleep(Duration::from_millis(100)) => {},
            }
        }
    }
}

async fn file_work<T: Send + 'static>(
    deadline: Instant,
    cancellation: &mut Cancellation,
    current: &Current,
    work: impl FnOnce(Arc<AtomicBool>) -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    let stopped = Arc::new(AtomicBool::new(false));
    let signal = Arc::clone(&stopped);
    let mut owner = tokio::task::spawn_blocking(move || work(signal));
    let reason = tokio::select! {
        biased;
        _ = cancellation.wait(current) => interrupted(),
        _ = tokio::time::sleep_until(deadline) => timed_out(),
        result = &mut owner => return result.map_err(|_| io::Error::other("画面文件处理失败"))?,
    };
    stopped.store(true, Ordering::Release);
    // A timed out/cancelled blocking writer must settle before its file drops.
    let _ = owner.await;
    Err(reason)
}

async fn capture_owned(
    request: CaptureRequest,
    deadline: Instant,
    current: Current,
    mut cancellation: Cancellation,
) -> io::Result<Capture> {
    let ticket = Arc::new(ticket(request.room_id)?);
    let outer = current;
    let captured = Arc::clone(&ticket);
    let current: Current = Arc::new(move || outer() && ticket_current(&captured));
    let directory = ticket.directory.clone();
    let segment = file_work(deadline, &mut cancellation, &current, move |stopped| {
        if stopped.load(Ordering::Acquire) {
            return Err(interrupted());
        }
        latest_segment(&directory)
    })
    .await?;
    if !current() {
        return Err(interrupted());
    }
    let cursor = FrameCursor {
        sequence: segment.sequence,
        discontinuity: segment.discontinuity,
        ..ticket.cursor.clone()
    };
    let Some(known) = request.known.filter(|known| known.same_generation(&cursor)) else {
        return Ok(Capture::Warming(cursor));
    };
    if known == cursor {
        return Ok(Capture::Unchanged(cursor));
    }
    // The producer's append_list discontinuity marker can leave its sliding
    // window without EXT-X-DISCONTINUITY-SEQUENCE. Session+increasing sequence
    // still proves a new completed segment; the marker alone is not a clock.
    if cursor.sequence <= known.sequence {
        return Ok(Capture::Warming(cursor));
    }
    let directory = ticket.directory.clone();
    // Full caller authorization is checked before/after the stage and by its
    // cancellation watcher, not rebuilt for every64KiB of local I/O.
    let copied_ticket = Arc::clone(&ticket);
    let copied_current: Current = Arc::new(move || ticket_current(&copied_ticket));
    let owned = file_work(deadline, &mut cancellation, &current, move |stopped| {
        copy_segment(&directory, &segment, deadline, &stopped, &copied_current)
    })
    .await?;
    if !current() {
        return Err(interrupted());
    }
    let command = frame_command(&owned.path, cursor.crop, request.max_pixels);
    let pid_file: Option<PathBuf> = None;
    #[cfg(all(test, target_os = "linux"))]
    let (command, pid_file) = tests::decoder_override(&owned.path).unwrap_or((command, pid_file));
    let output = command_output_cancellable(
        command,
        deadline,
        "live cache frame",
        cancellation.wait(&current),
        pid_file.as_deref(),
    )
    .await?;
    if !output.status.success() || !current() {
        return Err(unavailable());
    }
    let (width, height) = jpeg_dimensions(&output.stdout)?;
    Ok(Capture::Ready(CapturedFrame {
        cursor,
        origin: ticket.origin.clone(),
        jpeg: output.stdout,
        sampled_at_ms: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .min(u128::from(u64::MAX)) as u64,
        width,
        height,
    }))
}

struct Segment {
    name: String,
    sequence: u64,
    discontinuity: u64,
}

fn latest_segment(directory: &Path) -> io::Result<Segment> {
    let file = regular_file(&directory.join("index.m3u8"))?;
    if file.metadata()?.len() > MAX_PLAYLIST_BYTES {
        return Err(unavailable());
    }
    let mut bytes = Vec::new();
    file.take(MAX_PLAYLIST_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_PLAYLIST_BYTES {
        return Err(unavailable());
    }
    parse_playlist(std::str::from_utf8(&bytes).map_err(|_| unavailable())?)
}

fn parse_playlist(text: &str) -> io::Result<Segment> {
    if !text.starts_with("#EXTM3U\n") || !text.ends_with('\n') {
        return Err(unavailable());
    }
    let mut sequence = None;
    let mut discontinuity = 0u64;
    let mut duration = None;
    let mut latest = None;
    for line in text.lines().skip(1) {
        if let Some(value) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            if sequence.is_some() {
                return Err(unavailable());
            }
            sequence = Some(value.parse::<u64>().map_err(|_| unavailable())?);
        } else if let Some(value) = line.strip_prefix("#EXT-X-DISCONTINUITY-SEQUENCE:") {
            discontinuity = value.parse::<u64>().map_err(|_| unavailable())?;
        } else if line == "#EXT-X-DISCONTINUITY" {
            discontinuity = discontinuity.checked_add(1).ok_or_else(unavailable)?;
        } else if let Some(value) = line.strip_prefix("#EXTINF:") {
            if duration.is_some() {
                return Err(unavailable());
            }
            let value = value
                .split_once(',')
                .ok_or_else(unavailable)?
                .0
                .parse::<f64>()
                .map_err(|_| unavailable())?;
            if !value.is_finite() || value <= 0.0 {
                return Err(unavailable());
            }
            duration = Some(value);
        } else if !line.starts_with('#') && !line.is_empty() {
            let duration = duration.take().ok_or_else(unavailable)?;
            let index = sequence.ok_or_else(unavailable)?;
            let number = line
                .strip_prefix("segment_")
                .and_then(|v| v.strip_suffix(".ts"))
                .filter(|v| !v.is_empty() && v.len() <= 20 && v.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|v| v.parse::<u64>().ok())
                .ok_or_else(unavailable)?;
            if number != index {
                return Err(unavailable());
            }
            sequence = Some(index.checked_add(1).ok_or_else(unavailable)?);
            latest = (duration <= MAX_SEGMENT_SECONDS).then(|| Segment {
                name: line.to_owned(),
                sequence: index,
                discontinuity,
            });
        }
    }
    if duration.is_some() {
        return Err(unavailable());
    }
    latest.ok_or_else(unavailable)
}

fn regular_file(path: &Path) -> io::Result<std::fs::File> {
    if !std::fs::symlink_metadata(path)?.file_type().is_file() {
        return Err(unavailable());
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // READ | WRITE | DELETE: optional sampling must not pin relay teardown.
        options.share_mode(0x0000_0001 | 0x0000_0002 | 0x0000_0004);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(unavailable());
    }
    Ok(file)
}

struct OwnedSegment {
    path: PathBuf,
}

impl OwnedSegment {
    fn create() -> io::Result<(Self, std::fs::File)> {
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce).map_err(|_| io::Error::other("画面临时文件无法创建"))?;
        let path = std::env::temp_dir().join(format!(
            "bilistream-frame-{:032x}.ts",
            u128::from_le_bytes(nonce)
        ));
        let file = crate::storage::paths::create_private(&path)?;
        Ok((Self { path }, file))
    }
}

impl Drop for OwnedSegment {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn copy_segment(
    directory: &Path,
    segment: &Segment,
    deadline: Instant,
    stopped: &AtomicBool,
    current: &Current,
) -> io::Result<OwnedSegment> {
    let mut input = regular_file(&directory.join(&segment.name))?;
    let before = input.metadata()?;
    if before.len() == 0 || before.len() > MAX_SEGMENT_BYTES {
        return Err(unavailable());
    }
    let (owned, mut output) = OwnedSegment::create()?;
    let mut copied = 0u64;
    let mut buffer = [0u8; COPY_BLOCK];
    loop {
        if stopped.load(Ordering::Acquire) || !current() {
            return Err(interrupted());
        }
        if Instant::now() >= deadline {
            return Err(timed_out());
        }
        let read = input.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        copied += read as u64;
        if copied > MAX_SEGMENT_BYTES || copied > before.len() {
            return Err(unavailable());
        }
        output.write_all(&buffer[..read])?;
    }
    let after = input.metadata()?;
    if copied != before.len()
        || before.len() != after.len()
        || before.modified()? != after.modified()?
    {
        return Err(unavailable());
    }
    output.flush()?;
    drop(output);
    drop(input);
    Ok(owned)
}

fn frame_command(path: &Path, crop: Option<(u32, u32, u32, u32)>, max_pixels: u64) -> Command {
    let mut command = Command::new(executable_command("ffmpeg.exe", "ffmpeg"));
    configure_no_window(&mut command);
    command
        .args([
            "-nostdin",
            "-v",
            "error",
            "-filter_threads",
            "1",
            "-max_pixels",
        ])
        .arg(max_pixels.to_string())
        .args([
            "-threads",
            "1",
            "-max_alloc",
            "67108864",
            "-probesize",
            "2097152",
            "-analyzeduration",
            "3000000",
            "-protocol_whitelist",
            "file,pipe",
            "-f",
            "mpegts",
            "-i",
        ])
        .arg(path)
        .args([
            "-map",
            "0:v:0",
            "-an",
            "-sn",
            "-dn",
            "-frames:v",
            "1",
            "-vf",
        ]);
    let scale = format!("scale={MAX_SIDE}:{MAX_SIDE}:force_original_aspect_ratio=decrease");
    command
        .arg(match crop {
            Some((w, h, x, y)) => format!("crop={w}:{h}:{x}:{y},{scale}"),
            None => scale,
        })
        .args([
            "-c:v",
            "mjpeg",
            "-q:v",
            "4",
            "-threads:v",
            "1",
            "-f",
            "image2pipe",
            "pipe:1",
        ]);
    command
}

fn jpeg_dimensions(bytes: &[u8]) -> io::Result<(u32, u32)> {
    if bytes.len() > MAX_JPEG_BYTES
        || !bytes.starts_with(&[0xff, 0xd8])
        || !bytes.ends_with(&[0xff, 0xd9])
    {
        return Err(unavailable());
    }
    let (width, height) =
        image::ImageReader::with_format(Cursor::new(bytes), image::ImageFormat::Jpeg)
            .into_dimensions()
            .map_err(|_| unavailable())?;
    if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
        return Err(unavailable());
    }
    Ok((width, height))
}

fn unavailable() -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, "当前缓存没有可用画面")
}
fn busy() -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, "画面采集繁忙")
}
fn interrupted() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "画面采集已取消")
}
fn timed_out() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "画面采集超时")
}

#[cfg(test)]
pub(crate) mod tests;
