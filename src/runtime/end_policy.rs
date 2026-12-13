use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FfmpegExitResult {
    Unknown,
    Success,
    Failure,
    IdleDrain,
}

impl FfmpegExitResult {
    pub(super) fn from_exit(exit: ffmpeg::FfmpegRunExit) -> Self {
        match (exit.status, exit.stop_reason) {
            (
                _,
                Some(ffmpeg::FfmpegStopReason::Stalled | ffmpeg::FfmpegStopReason::StartupFailed),
            ) => Self::Failure,
            (Some(status), _) if !status.success() && !exit.terminated_by_supervisor => {
                Self::Failure
            }
            (_, Some(ffmpeg::FfmpegStopReason::IdleDrain)) => Self::IdleDrain,
            (Some(status), _) if status.success() => Self::Success,
            (_, None) => Self::Unknown,
        }
    }
}

/// The stop/restart signals and cluster gate read at the moment the source
/// m3u8 refetch misses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct EndSignals {
    /// This node may execute: cluster off, or it is the active node and not
    /// in the middle of a takeover (read-only `local_monitoring_allowed`).
    pub(super) node_active: bool,
    /// The stop/restart generation moved past the value captured when this
    /// ffmpeg session started. Flags left over from before do not count.
    pub(super) stop_or_restart_requested: bool,
    /// `MANUAL_RESTART` is set, which tells a restart apart from a stop.
    pub(super) restart_flag: bool,
}

pub(super) fn end_signals(
    session_generation: u64,
    generation: u64,
    restart_flag: bool,
    node_active: bool,
) -> EndSignals {
    EndSignals {
        node_active,
        stop_or_restart_requested: generation != session_generation,
        restart_flag,
    }
}

/// Captures the stop/restart generation for an ffmpeg session. The push loop
/// calls this right before each spawn; tests call the same function.
pub(super) fn capture_session_generation() -> u64 {
    stop_restart_generation()
}

/// Reads the live end signals against a captured session generation.
pub(super) fn current_end_signals(session_generation: u64, node_active: bool) -> EndSignals {
    end_signals(
        session_generation,
        stop_restart_generation(),
        was_manual_restart(),
        node_active,
    )
}

/// Unknown ids on either side are treated as the same broadcast.
pub(super) fn same_broadcast(session: Option<&str>, reading: Option<&str>) -> bool {
    match (session, reading) {
        (Some(session), Some(reading)) => session == reading,
        _ => true,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EndRecheckCancel {
    ClusterHandoff,
    ManualStop,
    ManualRestart,
}

/// Handoff (standby / mid-takeover) wins; then a request made during this
/// session is a restart when `MANUAL_RESTART` is set, otherwise a stop.
pub(super) fn end_recheck_cancel(signals: EndSignals) -> Option<EndRecheckCancel> {
    if !signals.node_active {
        Some(EndRecheckCancel::ClusterHandoff)
    } else if !signals.stop_or_restart_requested {
        None
    } else if signals.restart_flag {
        Some(EndRecheckCancel::ManualRestart)
    } else {
        Some(EndRecheckCancel::ManualStop)
    }
}

/// The source refetch made after ffmpeg exits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RefetchReading {
    /// The source answered and is live.
    Live {
        m3u8_url: Option<String>,
        stream_id: Option<String>,
    },
    /// The source answered and is not live: no new m3u8. This is the end.
    Offline,
    /// The status request itself failed (timeout, 5xx, transport). Not an end.
    Error,
}

impl RefetchReading {
    pub(super) fn from_result<E>(result: Result<SourceStatus, E>) -> Self {
        match result {
            Ok(SourceStatus {
                is_live: true,
                m3u8_url,
                video_id: stream_id,
                ..
            }) => RefetchReading::Live {
                m3u8_url,
                stream_id,
            },
            Ok(_) => RefetchReading::Offline,
            Err(_) => RefetchReading::Error,
        }
    }
}

/// Signals for marking the stream ended after the loop (M1). A restart whose
/// target is not live moved the generation itself, so that one exit skips the
/// generation check; `end_action` already chose to announce. The active-node
/// check and the once-per-broadcast `announced` flag still apply.
pub(super) fn post_loop_end_signals(
    reason: FfmpegLoopExitReason,
    mut signals: EndSignals,
) -> EndSignals {
    if matches!(reason, FfmpegLoopExitReason::IntentionalRestart { .. }) {
        signals.stop_or_restart_requested = false;
    }
    signals
}

/// How often the push loop samples whether data is moving.
pub(super) const PUSH_SAMPLE_INTERVAL: Duration = Duration::from_secs(5);

/// One reading of the push stats the status page shows (`stream_bitrate_kbps`,
/// `stream_speed`, `stream_time_secs`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct PushSample {
    pub(super) bitrate_kbps: Option<f32>,
    pub(super) speed: Option<f32>,
    pub(super) push_time_secs: Option<u32>,
}

pub(super) fn current_push_sample() -> PushSample {
    let stats = bilistream::plugins::get_ffmpeg_network_stats();
    PushSample {
        bitrate_kbps: stats.push_bitrate_kbps,
        speed: bilistream::plugins::get_ffmpeg_speed(),
        push_time_secs: stats.push_time_secs,
    }
}

/// Time an ffmpeg session spent moving data. An interval counts only when
/// both ends show bitrate > 0 and speed > 0 (the page's 转播中 rule) and the
/// stream time advanced across it (progress).
#[derive(Clone, Debug, Default)]
pub(super) struct PushMovingTime {
    pub(super) last: Option<(std::time::Instant, PushSample)>,
    pub(super) moving: Duration,
}

impl PushMovingTime {
    pub(super) fn sample(&mut self, now: std::time::Instant, sample: PushSample) {
        let moving = |s: &PushSample| {
            s.bitrate_kbps.is_some_and(|b| b > 0.0) && s.speed.is_some_and(|v| v > 0.0)
        };
        if let Some((then, prev)) = self.last {
            let progressed = matches!(
                (prev.push_time_secs, sample.push_time_secs),
                (Some(a), Some(b)) if b > a
            );
            if moving(&prev) && moving(&sample) && progressed {
                self.moving += now.saturating_duration_since(then);
            }
        }
        self.last = Some((now, sample));
    }
}

/// What the push loop does after one refetch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RefetchStep {
    /// Same broadcast still live: restart ffmpeg (with the fresh URL if any).
    Restart { m3u8_url: Option<String> },
    /// Request failed: go through the normal ffmpeg retry, nothing ends.
    Retry,
    /// The stream ended. `announce` is false when 直播结束 already went out
    /// for this broadcast. `timed_out` marks an end after
    /// `STREAM_END_ERROR_WINDOW` of request errors.
    Ended { announce: bool, timed_out: bool },
    /// Live with a different broadcast id: back to the outer loop.
    NewBroadcast,
    /// Miss while a stop/restart arrived or this node is not active.
    Cancelled(EndRecheckCancel),
}

/// The one shared "stream ended" state. It drives the 直播结束 danmaku, the
/// 换台 command gate (`DANMAKU_COMMANDS_ENABLED`), and through that gate the
/// public status page's `bilibili.enable_danmaku_command` switch button.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct StreamEndState {
    /// Broadcast this state belongs to (`platform:channel:stream id`).
    pub(super) stream_key: Option<String>,
    /// The id of that broadcast, for `same_broadcast`.
    pub(super) stream_id: Option<String>,
    /// The active node saw a real source-offline miss and nothing has come
    /// back live since.
    pub(super) ended: bool,
    /// 直播结束 was already sent for this broadcast.
    pub(super) announced: bool,
    /// Start of the current run of refetch request errors with no clear
    /// answer from the source. Cleared by any clear answer.
    pub(super) errors_since: Option<std::time::Instant>,
}

/// Request errors alone for this long (no clear "live" answer) end the stream.
/// There is no other retry limit in the push loop; see the changelog.
pub(super) const STREAM_END_ERROR_WINDOW: Duration = Duration::from_secs(600);

/// An ffmpeg session that pushed at least this long counts as a healthy push:
/// the stream was up, so an earlier run of status errors no longer counts
/// toward `STREAM_END_ERROR_WINDOW` (Clerk N1).
pub(super) const HEALTHY_PUSH_CLEARS_ERRORS: Duration = Duration::from_secs(60);

impl StreamEndState {
    /// A stream is starting. A different broadcast clears everything; the same
    /// broadcast coming back only clears `ended`, so the gate closes while it
    /// is live and a later miss does not announce twice.
    pub(super) fn start_session(&mut self, stream_key: String, stream_id: Option<&str>) {
        // Only a known, equal id is the same broadcast here: an unknown id
        // must not inherit the earlier `announced` (L1).
        let same = self.stream_key.as_deref() == Some(stream_key.as_str())
            && matches!((self.stream_id.as_deref(), stream_id), (Some(a), Some(b)) if a == b);
        if !same {
            self.announced = false;
        }
        self.stream_key = Some(stream_key);
        self.stream_id = stream_id.map(str::to_string);
        self.ended = false;
        self.errors_since = None;
    }

    /// Called when an ffmpeg session ends, before its refetch, with the time
    /// that session spent actually moving data (`PushMovingTime`). The error
    /// window only counts while the stream is down, so a healthy push of
    /// `HEALTHY_PUSH_CLEARS_ERRORS` or more clears it; a shorter one does not.
    pub(super) fn on_push_ended(&mut self, pushed_for: Duration) {
        if pushed_for >= HEALTHY_PUSH_CLEARS_ERRORS {
            self.errors_since = None;
        }
    }

    pub(super) fn on_refetch(
        &mut self,
        reading: RefetchReading,
        signals: EndSignals,
        now: std::time::Instant,
    ) -> RefetchStep {
        if !matches!(reading, RefetchReading::Error) {
            self.errors_since = None;
        }
        match reading {
            RefetchReading::Error => {
                let since = *self.errors_since.get_or_insert(now);
                if now.saturating_duration_since(since) < STREAM_END_ERROR_WINDOW {
                    return RefetchStep::Retry;
                }
                match self.mark_ended(signals) {
                    Some(announce) => {
                        self.errors_since = None;
                        RefetchStep::Ended {
                            announce,
                            timed_out: true,
                        }
                    }
                    None => RefetchStep::Cancelled(
                        end_recheck_cancel(signals).expect("mark_ended refused"),
                    ),
                }
            }
            RefetchReading::Live {
                m3u8_url,
                stream_id,
            } => {
                if !same_broadcast(self.stream_id.as_deref(), stream_id.as_deref()) {
                    return RefetchStep::NewBroadcast;
                }
                self.ended = false;
                RefetchStep::Restart { m3u8_url }
            }
            RefetchReading::Offline => match self.mark_ended(signals) {
                Some(announce) => RefetchStep::Ended {
                    announce,
                    timed_out: false,
                },
                None => {
                    RefetchStep::Cancelled(end_recheck_cancel(signals).expect("mark_ended refused"))
                }
            },
        }
    }

    /// Marks the stream ended unless this node is not active or a stop/restart
    /// arrived this session. Returns whether 直播结束 still has to be sent.
    /// Used by the refetch miss, the error window and the post-loop paths
    /// (B站 stopped first, M1), so all of them announce once and open 换台.
    pub(super) fn mark_ended(&mut self, signals: EndSignals) -> Option<bool> {
        if end_recheck_cancel(signals).is_some() {
            return None;
        }
        self.ended = true;
        let announce = !self.announced;
        self.announced = true;
        Some(announce)
    }

    /// Commands (and the page's 切换 button) open only on an ended stream, on
    /// an active node, with commands turned on in config.
    pub(super) fn commands_gate(&self, commands_configured: bool, node_active: bool) -> bool {
        self.ended && commands_configured && node_active
    }
}

/// What to announce once the push loop has exited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EndAction {
    SkipHandoff,
    SkipRestart,
    SkipEndCheckCancelled,
    SkipNewBroadcast,
    SkipManualStop,
    SkipWarning,
    /// Source ended: send the end danmaku. `bili_live` is false when the room
    /// is already offline; that send is best effort.
    AnnounceEnd {
        bili_live: bool,
    },
    /// Source still live and the room still live: transport interruption.
    AnnounceInterrupted,
    /// Source live, room stopped from elsewhere: no danmaku.
    BiliStoppedQuietly,
}

pub(super) fn end_action(
    reason: FfmpegLoopExitReason,
    manual_stop: bool,
    warning_skip: bool,
    source_live: bool,
    bili_live: bool,
) -> EndAction {
    if restart_exit_should_skip_end_danmaku(reason) {
        return match reason {
            FfmpegLoopExitReason::ClusterHandoff => EndAction::SkipHandoff,
            FfmpegLoopExitReason::EndCheckCancelled { .. } => EndAction::SkipEndCheckCancelled,
            FfmpegLoopExitReason::NewBroadcast => EndAction::SkipNewBroadcast,
            _ => EndAction::SkipRestart,
        };
    }
    if manual_stop && matches!(reason, FfmpegLoopExitReason::BiliStopped) {
        return EndAction::SkipManualStop;
    }
    if warning_skip {
        return EndAction::SkipWarning;
    }
    match (source_live, bili_live) {
        (false, bili_live) => EndAction::AnnounceEnd { bili_live },
        (true, true) => EndAction::AnnounceInterrupted,
        (true, false) => EndAction::BiliStoppedQuietly,
    }
}

/// The session 下播 cause this action implies, or `None` while the room is
/// still live: the notice must follow the room, never the push. `AutoStop` is
/// not here — it is emitted where the room is actually stopped.
pub(super) fn end_cause(action: EndAction, bili_live: bool) -> Option<BroadcastEndCause> {
    match action {
        EndAction::SkipManualStop => Some(BroadcastEndCause::ManualStop),
        // The danmaku handler records this when it stops the room; this path
        // covers a warning that took the room offline without it.
        EndAction::SkipWarning => (!bili_live).then_some(BroadcastEndCause::WarningCut),
        EndAction::AnnounceEnd { bili_live: false } => Some(BroadcastEndCause::SourceEnded),
        EndAction::BiliStoppedQuietly => Some(BroadcastEndCause::BiliStopped),
        _ => None,
    }
}

/// The 下播 cause for a room online-to-offline edge nobody here performed.
/// A source that ended and was not replaced is the cause: the room closed
/// because there was nothing left to relay, not because B站 took it away.
pub(super) fn room_offline_cause(source_ended: bool) -> BroadcastEndCause {
    if source_ended {
        BroadcastEndCause::SourceEnded
    } else {
        BroadcastEndCause::BiliStopped
    }
}

/// How long the B站 room waits after its source ended: a session already at
/// least the configured threshold old closes at once, a shorter one waits one
/// monitor interval in case a new source takes over. A zero (hand-edited)
/// interval still waits a second.
pub(super) fn auto_stop_delay(
    live_secs: i64,
    threshold_hours: u64,
    interval_secs: u64,
) -> Duration {
    let threshold_secs = threshold_hours.max(1).saturating_mul(3600) as i64;
    if live_secs >= threshold_secs {
        Duration::ZERO
    } else {
        Duration::from_secs(interval_secs.max(1))
    }
}

pub(super) fn end_danmaku_text(channel_name: &str, commands_enabled: bool) -> String {
    if commands_enabled {
        format!("{} 直播结束，可使用弹幕指令进行换台", channel_name)
    } else {
        format!("{} 直播结束", channel_name)
    }
}

pub(super) fn ffmpeg_exit_should_count_as_failure(
    ffmpeg_exit: FfmpegExitResult,
    source_is_live: bool,
    bili_is_live: bool,
    manual_restart: bool,
    manual_stop: bool,
    config_updated: bool,
    warning_skip: bool,
) -> bool {
    ffmpeg_exit == FfmpegExitResult::Failure
        && source_is_live
        && bili_is_live
        && !manual_restart
        && !manual_stop
        && !config_updated
        && !warning_skip
}
