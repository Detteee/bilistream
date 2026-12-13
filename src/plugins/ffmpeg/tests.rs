use super::*;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, ReadBuf};

#[test]
fn real_push_reader_cannot_clear_a_newer_same_name_warning_or_a_replaced_session() {
    use super::warning_test_support::ReaderFixture;
    run_supervisor_test(async {
        let warnings = Arc::new(WarningTracker::default());
        let a = BroadcastSource::new("YT", "示例频道 001", "UCexample001", Some("episode-1"));
        let a_owner = warnings.own_source(1, a.clone());
        warnings
            .mark_event(&mut warnings.capture_event(), None)
            .unwrap();
        drop(a_owner);
        let b = BroadcastSource::new("TW", "示例频道 002", "example002", Some("episode-2"));
        let newer_warning = warnings.clone();
        let old = ReaderFixture::prepared(2, b.clone(), warnings.clone(), move || {
            // The token belongs to A's first warning. A second warning is
            // received during source preparation before B is registered.
            newer_warning
                .mark_event(
                    &mut newer_warning.capture_event(),
                    Some("【转播】示例频道 001"),
                )
                .unwrap();
        })
        .await;
        old.feed(
            true,
            b"frame=120 time=00:00:02.00 bitrate=6000kbits/s speed=1x\n",
        )
        .await;
        assert!(
            warnings.snapshot().holds(&a),
            "positive output must compare the warning generation"
        );
        old.finish().await;
        let current = ReaderFixture::new(3, b, warnings.clone()).await;
        old.feed(
            true,
            b"frame=240 time=00:00:04.00 bitrate=6000kbits/s speed=1x\n",
        )
        .await;
        assert!(
            warnings.snapshot().holds(&a),
            "an old reader no longer owns the supervisor session"
        );
        current
            .feed(
                true,
                b"frame=60 time=00:00:01.00 bitrate=6000kbits/s speed=1x\n",
            )
            .await;
        assert!(!warnings.snapshot().has_hold());
        current.finish().await;
    });
}

#[test]
fn real_push_release_compares_full_raw_names_even_when_log_labels_are_equal() {
    use super::warning_test_support::ReaderFixture;
    run_supervisor_test(async {
        let warnings = Arc::new(WarningTracker::default());
        let prefix = "示例频道📺".repeat(10);
        let a = BroadcastSource::new(
            "YT",
            &format!("{prefix}甲"),
            "UCexample001",
            Some("episode-1"),
        );
        let b = BroadcastSource::new(
            "YT",
            &format!("{prefix}乙"),
            "UCexample002",
            Some("episode-2"),
        );
        let display_a =
            FfmpegStreamIdentity::new("ca", "YT", &a.channel_name, &a.channel_id).to_string();
        let display_b =
            FfmpegStreamIdentity::new("ca", "YT", &b.channel_name, &b.channel_id).to_string();
        assert_eq!(display_a, display_b);
        let owner = warnings.own_source(1, a.clone());
        warnings
            .mark_event(&mut warnings.capture_event(), None)
            .unwrap();
        drop(owner);
        let pushing = ReaderFixture::new(2, b, warnings.clone()).await;
        pushing
            .feed(
                true,
                b"frame=60 time=00:00:01.00 bitrate=6000kbits/s speed=1x\n",
            )
            .await;
        assert!(!warnings.snapshot().holds(&a));
        pushing.finish().await;
    });
}

#[test]
fn run_diagnostic_capture_keeps_safe_classes_and_original_run_after_teardown() {
    let first = FfmpegRunHistory::default();
    let second = FfmpegRunHistory::default();
    let first_context = SessionLogContext::new(
        FfmpegStreamIdentity::new("jp", "YT", "甲", "one").with_history(first.clone()),
        FfmpegSession { run: 1, ordinal: 1 },
    );
    let second_context = SessionLogContext::new(
        FfmpegStreamIdentity::new("jp", "TW", "乙", "two").with_history(second.clone()),
        FfmpegSession { run: 2, ordinal: 2 },
    );
    let mut first_reporter = StderrReporter::new(ChildLogContext::new(
        &first_context,
        ChildRole::Ffmpeg(FfmpegStatsRole::Push),
        Some(1),
    ));
    let mut second_reporter = StderrReporter::new(ChildLogContext::new(
        &second_context,
        ChildRole::Ffmpeg(FfmpegStatsRole::Push),
        Some(2),
    ));
    handle_ffmpeg_stderr_line(
        "HTTP error 403 at https://example.invalid/live?token=SYNTHETIC",
        "info",
        &mut first_reporter,
        false,
    );
    assert_eq!(first.diagnostic().as_deref(), Some("HTTP 403"));
    assert_eq!(second.diagnostic(), None);
    handle_ffmpeg_stderr_line("Broken pipe", "info", &mut second_reporter, false);
    handle_ffmpeg_stderr_line("Connection timed out", "info", &mut first_reporter, false);
    drop(first_reporter);
    drop(first_context);
    assert_eq!(first.diagnostic().as_deref(), Some("timeout"));
    assert_eq!(second.diagnostic().as_deref(), Some("broken pipe"));
}

#[test]
fn stuck_fact_uses_original_observation_and_is_emitted_once_after_attachment() {
    let bus = Arc::new(crate::events::Bus::new());
    let mut rx = bus.register("run-facts", 8, |_| true);
    bus.seal();
    crate::events::with_sync_test_bus(bus, || {
        let history = FfmpegRunHistory::default();
        history.record_stuck(100, "no_stats");
        assert!(
            rx.try_recv().is_err(),
            "spawn has not attached a relay session yet"
        );
        history.attach(9, 3);
        history.attach(10, 4);
        history.record_stuck(110, "low_speed");
    });
    let event = rx.try_recv().unwrap();
    assert_eq!(event.at, 100);
    assert!(matches!(
        event.kind,
        crate::history::EventKind::FfmpegStuck {
            seq: 9,
            run: 3,
            reason: "no_stats"
        }
    ));
    assert!(rx.try_recv().is_err());
}

#[test]
fn idle_source_drain_does_not_count_as_a_stuck_run() {
    assert_eq!(
        StuckReason::IdleDrain { elapsed_secs: 10 }.history_reason(),
        None
    );
    assert_eq!(
        StuckReason::NoStats {
            elapsed_secs: 10,
            source: "推流"
        }
        .history_reason(),
        Some("no_stats")
    );
    assert_eq!(
        StuckReason::StreamTimeFrozen { elapsed_secs: 10 }.history_reason(),
        Some("stream_time_frozen")
    );
    assert_eq!(
        StuckReason::LowSpeed { elapsed_secs: 10 }.history_reason(),
        Some("low_speed")
    );
}

#[derive(Clone, Default)]
struct TestLogWriter(Arc<StdMutex<Vec<u8>>>);

impl Write for TestLogWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn capture_logs(run: impl FnOnce()) -> String {
    let output = TestLogWriter::default();
    let writer = output.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_target(false)
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(move || writer.clone())
        .finish();
    tracing::subscriber::with_default(subscriber, run);
    let bytes = output.0.lock().unwrap().clone();
    String::from_utf8(bytes).unwrap()
}

struct TestStderr {
    chunks: VecDeque<Vec<u8>>,
    offset: usize,
    yield_next: bool,
    error: Option<std::io::Error>,
}

impl TestStderr {
    fn new(bytes: &[u8], chunk_size: usize) -> Self {
        Self {
            chunks: bytes.chunks(chunk_size).map(<[u8]>::to_vec).collect(),
            offset: 0,
            yield_next: false,
            error: None,
        }
    }
}

impl AsyncRead for TestStderr {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        output: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        if self.yield_next {
            self.yield_next = false;
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        if let Some(chunk) = self.chunks.front() {
            let count = output.remaining().min(chunk.len() - self.offset);
            output.put_slice(&chunk[self.offset..self.offset + count]);
            let complete = self.offset + count == chunk.len();
            self.offset += count;
            if complete {
                self.chunks.pop_front();
                self.offset = 0;
            }
            self.yield_next = true;
            Poll::Ready(Ok(()))
        } else if let Some(error) = self.error.take() {
            Poll::Ready(Err(error))
        } else {
            Poll::Ready(Ok(()))
        }
    }
}

fn reader_context(session: FfmpegSession, role: ChildRole) -> ChildLogContext {
    ChildLogContext::new(&test_context(session), role, Some(12345))
}

fn test_context(session: FfmpegSession) -> SessionLogContext {
    SessionLogContext::new(
        FfmpegStreamIdentity::new("jp", "YT", "示例频道001", "example-channel-001"),
        session,
    )
}

#[cfg(unix)]
fn test_child(child: Child, session: FfmpegSession) -> FfmpegChild {
    FfmpegChild {
        log: ChildLogContext::new(
            &test_context(session),
            ChildRole::Ffmpeg(FfmpegStatsRole::Push),
            child.id(),
        ),
        child: child.into(),
    }
}

fn empty_process(session: FfmpegSession) -> FfmpegProcess {
    FfmpegProcess {
        session,
        log: test_context(session),
        tasks: SessionTasks::default(),
        children: Vec::new(),
        ingest: None,
        pid: None,
        cache_dir: None,
        capture: frame::Launch::default(),
        _warning_owner: None,
        #[cfg(target_os = "linux")]
        restart_guardian: None,
    }
}

#[test]
fn stderr_reader_preserves_split_utf8_delimiters_and_final_diagnostic() {
    let output = capture_logs(|| {
        run_supervisor_test(async {
            let session = FfmpegSession {
                run: 41,
                ordinal: 41,
            };
            let supervisor = ProcessSupervisor::default();
            *supervisor.lock().await = Some(empty_process(session));
            let bytes = concat!(
            "ERROR 示例诊断 rtmp://example.invalid/live/SYNTHETIC_RTMP?key=SYNTHETIC_KEY Broken pipe\r\n",
            "WARNING Cookie: SESSDATA=SYNTHETIC_COOKIE\r",
            "Conversion failed!"
        );
            monitor_ffmpeg_stderr(
                &supervisor,
                TestStderr::new(bytes.as_bytes(), 1),
                "debug",
                reader_context(session, ChildRole::Ffmpeg(FfmpegStatsRole::Push)),
            )
            .await;
        })
    });
    assert_eq!(output.lines().count(), 3, "{output}");
    assert!(output.contains("ERROR [jp] [YT] 示例频道001_41 推流"));
    assert!(output.contains("示例诊断"));
    assert_eq!(output.matches("Broken pipe").count(), 1);
    assert_eq!(output.matches("Conversion failed").count(), 1);
    assert!(output.contains("WARN [jp]"), "{output}");
    assert!(!output.contains('�'));
    assert!(!output.contains("SYNTHETIC_"));
    assert!(!output.contains("example.invalid"));
}

#[test]
fn stderr_reader_flushes_fragment_and_reports_read_error_once() {
    let output = capture_logs(|| {
        run_supervisor_test(async {
            let session = FfmpegSession {
                run: 42,
                ordinal: 42,
            };
            let supervisor = ProcessSupervisor::default();
            *supervisor.lock().await = Some(empty_process(session));
            let mut stderr = TestStderr::new(b"Broken pipe", 2);
            stderr.error = Some(std::io::Error::other(
            "HTTP 502 https://SYNTHETIC_USER:SYNTHETIC_PASSWORD@proxy.invalid/read token=SYNTHETIC_TOKEN",
        ));
            monitor_ffmpeg_stderr(
                &supervisor,
                stderr,
                "error",
                reader_context(session, ChildRole::Ingest),
            )
            .await;
        })
    });
    assert_eq!(output.lines().count(), 2, "{output}");
    assert_eq!(output.matches("Broken pipe").count(), 1);
    assert_eq!(output.matches("读取诊断失败").count(), 1);
    assert!(output.contains("_42 摄取"));
    assert!(output.contains("HTTP 502"));
    assert!(!output.contains("SYNTHETIC_"));
    assert!(!output.contains("proxy.invalid"));
}

#[test]
fn oversized_stderr_discards_secret_tail_through_the_delimiter() {
    let mut diagnostic = b"ERROR rtmp://example.invalid/live/".to_vec();
    diagnostic.resize(STDERR_LINE_LIMIT + 20, b'x');
    diagnostic.extend_from_slice(
        b"SYNTHETIC_UNLABELLED_TAIL\nWARNING next diagnostic\nConversion failed!",
    );
    let output = capture_logs(|| {
        run_supervisor_test(async {
            let session = FfmpegSession {
                run: 43,
                ordinal: 43,
            };
            let supervisor = ProcessSupervisor::default();
            *supervisor.lock().await = Some(empty_process(session));
            monitor_ffmpeg_stderr(
                &supervisor,
                TestStderr::new(&diagnostic, 8191),
                "debug",
                reader_context(session, ChildRole::Ffmpeg(FfmpegStatsRole::Cache)),
            )
            .await;
        })
    });
    assert_eq!(output.lines().count(), 3, "{output}");
    assert_eq!(output.matches("原始行超过64 KiB，已截断").count(), 1);
    assert!(output.contains("[诊断续行已省略]"));
    assert!(output.contains("Conversion failed"));
    assert!(output.lines().all(|line| line.len() < 600));
    assert!(!output.contains("SYNTHETIC_UNLABELLED_TAIL"));
    assert!(!output.contains("example.invalid"));
}

#[cfg(target_os = "linux")]
#[test]
fn resumed_reader_drops_partial_credentials_until_a_complete_stats_boundary() {
    use tracing::instrument::WithSubscriber;

    run_supervisor_test(async {
        let output = TestLogWriter::default();
        let writer = output.clone();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_target(false)
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(move || writer.clone())
            .finish();
        async {
            reset_stopped_tracking_state();
            let session = FfmpegSession {
                run: 45,
                ordinal: 45,
            };
            let supervisor = ProcessSupervisor::default();
            *supervisor.lock().await = Some(empty_process(session));
            let before = PUSH_STATS_SEQUENCE.load(Ordering::Acquire);
            monitor_ffmpeg_stderr_inner(
                &supervisor,
                TestStderr::new(
                    concat!(
                        "SYNTHETIC_PARTIAL_TOKEN time=00:00:99.00 speed=99x\r",
                        "ERROR SYNTHETIC_UNLABELLED_CONTINUATION\n",
                        "frame=40 time=00:00:02.00 bitrate=2000kbits/s speed=1x\r",
                        "ERROR safe diagnostic after intact stats\n",
                    )
                    .as_bytes(),
                    3,
                ),
                "debug",
                reader_context(session, ChildRole::Ffmpeg(FfmpegStatsRole::Push)),
                true,
            )
            .await;
            assert_eq!(PUSH_STATS_SEQUENCE.load(Ordering::Acquire), before + 1);
            assert_eq!(LAST_STREAM_TIME.load(Ordering::Relaxed), 2);
            assert_eq!(FFMPEG_PUSH_FRAME.load(Ordering::Relaxed), 40);
            assert_eq!(get_ffmpeg_speed(), Some(1.0));
            reset_stopped_tracking_state();
        }
        .with_subscriber(subscriber)
        .await;
        let captured = String::from_utf8(output.0.lock().unwrap().clone()).unwrap();
        assert!(
            captured.contains("safe diagnostic after intact stats"),
            "{captured}"
        );
        assert!(captured.contains("[诊断续行已省略]"), "{captured}");
        assert!(!captured.contains("SYNTHETIC_"), "{captured}");
    });
}

#[test]
fn interleaved_children_and_replacement_keep_their_owned_identity() {
    let output = capture_logs(|| {
        run_supervisor_test(async {
            let session = FfmpegSession {
                run: 44,
                ordinal: 44,
            };
            let supervisor = ProcessSupervisor::default();
            *supervisor.lock().await = Some(empty_process(session));
            let cache = monitor_ffmpeg_stderr(
                &supervisor,
                TestStderr::new(b"HTTP error 403 Forbidden\nBroken pipe\n", 4),
                "error",
                reader_context(session, ChildRole::Ffmpeg(FfmpegStatsRole::Cache)),
            );
            let push = monitor_ffmpeg_stderr(
                &supervisor,
                TestStderr::new(b"Broken pipe\nERROR writing trailer: Broken pipe\n", 4),
                "error",
                reader_context(session, ChildRole::Ffmpeg(FfmpegStatsRole::Push)),
            );
            tokio::join!(cache, push);

            let replacement = FfmpegSession {
                run: 45,
                ordinal: 45,
            };
            let identity =
                FfmpegStreamIdentity::new("ca", "TW", "示例频道002", "example-channel-002");
            let context = SessionLogContext::new(identity, replacement);
            *supervisor.lock().await = Some(FfmpegProcess {
                log: context.clone(),
                ..empty_process(replacement)
            });
            monitor_ffmpeg_stderr(
                &supervisor,
                TestStderr::new(b"Broken pipe", 4),
                "error",
                ChildLogContext::new(
                    &context,
                    ChildRole::Ffmpeg(FfmpegStatsRole::Push),
                    Some(54321),
                ),
            )
            .await;
        })
    });
    assert!(output.contains("[jp] [YT] 示例频道001_44 缓存 HTTP error 403 Forbidden"));
    assert!(output.contains("[jp] [YT] 示例频道001_44 缓存 Broken pipe"));
    assert!(output.contains("[jp] [YT] 示例频道001_44 推流 Broken pipe"));
    assert!(output.contains("[ca] [TW] 示例频道002_45 推流 Broken pipe"));
    assert!(output.contains("已合并 1 条重复诊断"));
    assert_eq!(output.lines().count(), 5, "{output}");
}

#[test]
fn wrapped_native_credentials_stay_hidden_until_the_next_stats_boundary() {
    let output = capture_logs(|| {
        run_supervisor_test(async {
            reset_ffmpeg_tracking_state();
            let session = FfmpegSession {
                run: 55,
                ordinal: 55,
            };
            let supervisor = ProcessSupervisor::default();
            *supervisor.lock().await = Some(empty_process(session));
            monitor_ffmpeg_stderr(
                &supervisor,
                TestStderr::new(
                    concat!(
                        "ERROR opening rtmp://example.invalid/live/\r\n",
                        "SYNTHETIC_UNLABELLED_CREDENTIAL\n",
                        "Server returned 403 Forbidden\n",
                        "Broken pipe\n",
                        "frame=0 fps=0 time=00:00:00.00 bitrate=0kbits/s speed=0x\r",
                        "WARNING new independent diagnostic"
                    )
                    .as_bytes(),
                    3,
                ),
                "debug",
                reader_context(session, ChildRole::Ingest),
            )
            .await;
            reset_stopped_tracking_state();
        })
    });
    assert_eq!(output.lines().count(), 5, "{output}");
    assert!(output.contains("[诊断续行已省略]"));
    assert!(output.contains("HTTP 403"), "{output}");
    assert!(output.contains("Broken pipe"));
    assert!(output.contains("WARNING new independent diagnostic"));
    assert!(!output.contains("SYNTHETIC_"));
    assert!(!output.contains("example.invalid"));
}

#[test]
fn sensitive_or_truncated_stats_keep_wrapped_tails_private() {
    let mut diagnostic = concat!(
        "frame=1 fps=1 time=00:00:01.00 bitrate=0kbits/s speed=0x token=SYNTHETIC_STATS_TOKEN\n",
        "SYNTHETIC_STATS_TOKEN_TAIL\n",
        "frame=2 fps=2 time=00:00:02.00 bitrate=0kbits/s speed=0x\r",
        "WARNING independent diagnostic\n"
    )
    .as_bytes()
    .to_vec();
    let oversized_start = diagnostic.len();
    diagnostic.extend_from_slice(b"frame=3 fps=3 time=00:00:03.00 bitrate=0kbits/s speed=0x ");
    diagnostic.resize(oversized_start + STDERR_LINE_LIMIT + 5, b'x');
    diagnostic.extend_from_slice(b"\nSYNTHETIC_TRUNCATED_STATS_TAIL\n");
    let output = capture_logs(|| {
        run_supervisor_test(async {
            reset_ffmpeg_tracking_state();
            let session = FfmpegSession {
                run: 57,
                ordinal: 57,
            };
            let supervisor = ProcessSupervisor::default();
            *supervisor.lock().await = Some(empty_process(session));
            monitor_ffmpeg_stderr(
                &supervisor,
                TestStderr::new(&diagnostic, 8191),
                "debug",
                reader_context(session, ChildRole::Ffmpeg(FfmpegStatsRole::Push)),
            )
            .await;
            assert_eq!(FFMPEG_PUSH_FRAME.load(Ordering::Relaxed), 3);
            assert_eq!(optional_f32_from_atomic_bits(&FFMPEG_PUSH_FPS), Some(3.0));
            assert_eq!(LAST_STREAM_TIME.load(Ordering::Relaxed), 3);
            assert!(LAST_PUSH_PROGRESS_TIME.load(Ordering::Relaxed) > 0);
            assert_eq!(LAST_CACHE_PROGRESS_TIME.load(Ordering::Relaxed), 0);
            reset_stopped_tracking_state();
        })
    });
    assert!(
        output.contains("WARNING independent diagnostic"),
        "{output}"
    );
    assert!(!output.contains("SYNTHETIC_"), "{output}");
    assert!(!output.contains("已观察到推流"), "{output}");
}

#[test]
fn native_warning_then_error_preserves_severity_and_new_failure() {
    let output = capture_logs(|| {
        run_supervisor_test(async {
            let session = FfmpegSession {
                run: 58,
                ordinal: 58,
            };
            let supervisor = ProcessSupervisor::default();
            *supervisor.lock().await = Some(empty_process(session));
            monitor_ffmpeg_stderr(
                &supervisor,
                TestStderr::new(
                    concat!(
                        "WARNING Connection reset; retrying\n",
                        "Connection reset by peer\n",
                        "[HLS] KEEPALIVE request failed: Input/output ERROR\n",
                        "Permission denied\n",
                        "End of file\n",
                        "No space left on device\n",
                        "Protocol not found\n"
                    )
                    .as_bytes(),
                    7,
                ),
                "error",
                reader_context(session, ChildRole::Ffmpeg(FfmpegStatsRole::Cache)),
            )
            .await;
        })
    });
    let lines: Vec<_> = output.lines().collect();
    assert_eq!(lines.len(), 7, "{output}");
    assert!(lines[0].trim_start().starts_with("WARN "), "{output}");
    assert!(lines[1].starts_with("ERROR "), "{output}");
    assert!(lines[1].contains("Connection reset by peer"), "{output}");
    assert!(lines[2].starts_with("DEBUG "), "{output}");
    assert!(
        lines[3..].iter().all(|line| line.starts_with("ERROR ")),
        "{output}"
    );
    assert!(!output.contains("已合并"), "{output}");
}

#[test]
fn repeated_child_error_classes_have_bounded_summaries_and_terminal_output() {
    let output = capture_logs(|| {
        let mut reporter = StderrReporter::new(reader_context(
            FfmpegSession {
                run: 46,
                ordinal: 46,
            },
            ChildRole::Ingest,
        ));
        let now = reporter.log.started;
        reporter.diagnostic("Broken pipe", "debug", false, now);
        for index in 1..=20 {
            reporter.diagnostic(
                "ERROR writing trailer: Broken pipe",
                "debug",
                false,
                now + Duration::from_secs(index * 15),
            );
        }
        reporter.diagnostic(
            "Broken pipe",
            "debug",
            false,
            now + Duration::from_secs(301),
        );
        reporter.diagnostic(
            "ERROR new decoder failure",
            "debug",
            false,
            now + Duration::from_secs(302),
        );
        reporter.diagnostic(
            "[hls] keepalive request failed: Connection reset",
            "debug",
            false,
            now + Duration::from_secs(303),
        );
        reporter.repeat_summary("诊断读取结束", now + Duration::from_secs(304));
    });
    assert_eq!(
        output
            .lines()
            .filter(|line| line.contains("Broken pipe"))
            .count(),
        3,
        "{output}"
    );
    assert!(output.contains("已合并 20 条重复诊断"));
    assert!(output.contains("诊断读取结束；已合并 1 条重复诊断"));
    assert!(output.contains("ERROR [jp] [YT] 示例频道001_46 摄取 ERROR new decoder failure"));
    assert!(output
        .lines()
        .any(|line| line.starts_with("DEBUG") && line.contains("keepalive request failed")));
}

struct PausedStderr {
    fragment: Option<&'static [u8]>,
    waiting: Option<tokio::sync::oneshot::Sender<()>>,
    release: tokio::sync::oneshot::Receiver<()>,
}

impl AsyncRead for PausedStderr {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        output: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        if let Some(fragment) = self.fragment.take() {
            output.put_slice(fragment);
            return Poll::Ready(Ok(()));
        }
        if let Some(waiting) = self.waiting.take() {
            let _ = waiting.send(());
        }
        Pin::new(&mut self.release).poll(cx).map(|_| Ok(()))
    }
}

#[test]
fn stale_reader_eof_never_flushes_into_a_replacement_session() {
    let output = capture_logs(|| {
        run_supervisor_test(async {
            let supervisor = Arc::new(ProcessSupervisor::default());
            let old = FfmpegSession {
                run: 47,
                ordinal: 47,
            };
            *supervisor.lock().await = Some(empty_process(old));
            let (waiting_tx, waiting_rx) = tokio::sync::oneshot::channel();
            let (release_tx, release_rx) = tokio::sync::oneshot::channel();
            let reader = tokio::spawn({
                let supervisor = supervisor.clone();
                async move {
                    monitor_ffmpeg_stderr(
                        &supervisor,
                        PausedStderr {
                            fragment: Some(b"ERROR stale unterminated diagnostic"),
                            waiting: Some(waiting_tx),
                            release: release_rx,
                        },
                        "debug",
                        reader_context(old, ChildRole::Ingest),
                    )
                    .await;
                }
            });
            waiting_rx.await.unwrap();
            *supervisor.lock().await = Some(empty_process(FfmpegSession {
                run: 48,
                ordinal: 48,
            }));
            release_tx.send(()).unwrap();
            reader.await.unwrap();
            assert_eq!(
                supervisor.lock().await.as_ref().unwrap().session,
                FfmpegSession {
                    run: 48,
                    ordinal: 48
                }
            );
        })
    });
    assert!(output.is_empty(), "{output}");
}

#[test]
fn aborting_an_owned_reader_does_not_drain_or_emit_its_partial_diagnostic() {
    let output = capture_logs(|| {
        run_supervisor_test(async {
            let supervisor = Arc::new(ProcessSupervisor::default());
            let session = FfmpegSession {
                run: 49,
                ordinal: 49,
            };
            let (waiting_tx, waiting_rx) = tokio::sync::oneshot::channel();
            let (release_tx, release_rx) = tokio::sync::oneshot::channel();
            let (dropped_tx, dropped_rx) = tokio::sync::oneshot::channel::<()>();
            let mut process = empty_process(session);
            process.tasks.0.push(tokio::spawn({
                let supervisor = supervisor.clone();
                async move {
                    let _on_drop = dropped_tx;
                    monitor_ffmpeg_stderr(
                        &supervisor,
                        PausedStderr {
                            fragment: Some(b"Broken pipe from an aborted reader"),
                            waiting: Some(waiting_tx),
                            release: release_rx,
                        },
                        "debug",
                        reader_context(session, ChildRole::Ingest),
                    )
                    .await;
                }
            }));
            *supervisor.lock().await = Some(process);
            waiting_rx.await.unwrap();
            *supervisor.lock().await = Some(empty_process(FfmpegSession {
                run: 50,
                ordinal: 50,
            }));
            assert!(tokio::time::timeout(Duration::from_secs(1), dropped_rx)
                .await
                .unwrap()
                .is_err());
            assert!(
                release_tx.send(()).is_err(),
                "abort must drop the blocked reader"
            );
        })
    });
    assert!(output.is_empty(), "{output}");
}

#[test]
fn reader_stats_preserve_meters_and_only_observed_push_reports_publishing() {
    let session = FfmpegSession {
        run: 51,
        ordinal: 51,
    };
    let push_log = reader_context(session, ChildRole::Ffmpeg(FfmpegStatsRole::Push));
    let startup = capture_logs(|| push_log.started());
    assert!(startup.contains("进程已启动（pid 12345）"));
    assert!(!startup.contains("已观察到推流"));

    let output = capture_logs(|| {
        run_supervisor_test(async {
            reset_ffmpeg_tracking_state();
            FFMPEG_CACHE_BITRATE_KBPS.store(910.0_f32.to_bits(), Ordering::Relaxed);
            let supervisor = ProcessSupervisor::default();
            *supervisor.lock().await = Some(empty_process(session));
            monitor_ffmpeg_stderr(
                &supervisor,
                TestStderr::new(
                    b"frame=60 fps=60 time=00:00:04.00 bitrate=9999kbits/s speed=1.5x\r",
                    5,
                ),
                "debug",
                reader_context(session, ChildRole::Ffmpeg(FfmpegStatsRole::Cache)),
            )
            .await;
            assert_eq!(f32_from_atomic_bits(&FFMPEG_CACHE_SPEED), Some(1.5));
            assert_eq!(
                f32_from_atomic_bits(&FFMPEG_CACHE_BITRATE_KBPS),
                Some(910.0)
            );
            assert_eq!(FFMPEG_CACHE_TIME_SECS.load(Ordering::Relaxed), 4);
            assert!(LAST_CACHE_PROGRESS_TIME.load(Ordering::Relaxed) > 0);
            assert_eq!(LAST_PUSH_PROGRESS_TIME.load(Ordering::Relaxed), 0);
            assert_eq!(LAST_STREAM_TIME.load(Ordering::Relaxed), 0);

            monitor_ffmpeg_stderr(&supervisor,
            TestStderr::new(concat!(
                "frame=0 fps=0 time=00:00:00.00 bitrate=0kbits/s speed=0x\r\n",
                "frame=120 fps=60 time=00:00:02.00 bitrate=6000kbits/s speed=1x ERROR token=SYNTHETIC_STATS_TOKEN\r",
                "frame=180 fps=60 size=96KiB time=00:00:03.00 bitrate=4000kbits/s speed=1x"
            ).as_bytes(), 7), "debug", push_log,
        ).await;
            assert_eq!(f32_from_atomic_bits(&FFMPEG_SPEED), Some(1.0));
            assert_eq!(f32_from_atomic_bits(&FFMPEG_BITRATE_KBPS), Some(6_000.0));
            assert_eq!(FFMPEG_TOTAL_BYTES.load(Ordering::Relaxed), 96 * 1024);
            assert_eq!(FFMPEG_PUSH_FRAME.load(Ordering::Relaxed), 180);
            assert_eq!(optional_f32_from_atomic_bits(&FFMPEG_PUSH_FPS), Some(60.0));
            assert_eq!(LAST_STREAM_TIME.load(Ordering::Relaxed), 3);
            assert!(LAST_STREAM_TIME_UPDATE.load(Ordering::Relaxed) > 0);
            assert!(LAST_PUSH_PROGRESS_TIME.load(Ordering::Relaxed) > 0);
            assert_eq!(LOW_SPEED_SINCE.load(Ordering::Relaxed), 0);
            reset_stopped_tracking_state();
        })
    });
    assert_eq!(output.lines().count(), 1, "{output}");
    assert!(output.contains("_51 推流 已观察到推流输出"));
    assert!(!output.contains("SYNTHETIC_STATS_TOKEN"));
}

#[test]
fn restart_request_bumps_generation_and_clearing_does_not_rewind_it() {
    run_supervisor_test(async {
        let before = stop_restart_generation();
        set_manual_restart();
        let after = stop_restart_generation();
        assert!(after > before);
        clear_manual_restart();
        assert!(stop_restart_generation() >= after);
    });
}

#[test]
fn restart_intent_waits_for_final_exec_guard_without_emitting_a_fence() {
    run_supervisor_test(async {
        clear_manual_restart();
        let fence_events = FFMPEG_SUPERVISOR.fencing.subscribe();
        let final_guard = FFMPEG_SUPERVISOR.fencing.borrow();
        let before = stop_restart_generation();
        let (started, ready) = std::sync::mpsc::channel();
        let (completed, result) = std::sync::mpsc::channel();
        let request = std::thread::spawn(move || {
            started.send(()).unwrap();
            set_manual_restart();
            completed.send(()).unwrap();
        });
        ready.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(result.recv_timeout(Duration::from_millis(30)).is_err());
        assert_eq!(stop_restart_generation(), before);
        drop(final_guard);
        result.recv_timeout(Duration::from_secs(1)).unwrap();
        request.join().unwrap();
        assert!(stop_restart_generation() > before);
        assert!(!fence_events.has_changed().unwrap());
        clear_manual_restart();
    });
}

#[test]
fn admitted_new_session_consumes_prior_intents_without_rewinding_generation() {
    run_supervisor_test(async {
        let supervisor = ProcessSupervisor::default();
        assert!(supervisor.stop_matching(None, true, None, async {}).await);
        set_manual_restart();
        let generation = stop_restart_generation();
        let registry = supervisor.lock().await;
        assert!(was_manual_stop());
        assert!(was_manual_restart());
        assert!(supervisor.admit_launch(&registry, generation));
        assert!(!was_manual_stop());
        assert!(!was_manual_restart());
        assert_eq!(stop_restart_generation(), generation);
        set_manual_restart();
        assert!(was_manual_restart());
        assert!(stop_restart_generation() > generation);
        clear_manual_restart();
    });
}

#[test]
fn launch_admission_keeps_newer_intents_and_refuses_occupied_or_fenced_registry() {
    run_supervisor_test(async {
        let supervisor = ProcessSupervisor::default();
        clear_manual_stop();
        clear_manual_restart();
        let generation = stop_restart_generation();
        set_manual_restart();
        let mut registry = supervisor.lock().await;
        assert!(!supervisor.admit_launch(&registry, generation));
        assert!(was_manual_restart());
        let current = stop_restart_generation();
        *registry = Some(empty_process(FfmpegSession {
            run: 72,
            ordinal: 72,
        }));
        assert!(!supervisor.admit_launch(&registry, current));
        assert!(was_manual_restart());
        registry.take();
        supervisor.fencing.send_replace(true);
        assert!(!supervisor.admit_launch(&registry, current));
        assert!(was_manual_restart());
        supervisor.fencing.send_replace(false);
        clear_manual_restart();
        drop(registry);
        assert!(supervisor.stop_matching(None, true, None, async {}).await);
        let registry = supervisor.lock().await;
        assert!(!supervisor.admit_launch(&registry, current));
        assert!(was_manual_stop());
        clear_manual_stop();
    });
}

#[cfg(target_os = "linux")]
#[test]
fn actual_child_exit_and_manual_stop_have_numeric_truthful_outcomes() {
    let output = capture_logs(|| {
        run_supervisor_test(async {
            clear_manual_stop();
            let session = FfmpegSession {
                run: 52,
                ordinal: 52,
            };
            let mut command = Command::new("sh");
            command.args(["-c", "exit 7"]).kill_on_drop(true);
            let child = FFMPEG_SUPERVISOR.spawn(&mut command).unwrap();
            let log = ChildLogContext::new(
                &test_context(session),
                ChildRole::Ffmpeg(FfmpegStatsRole::Cache),
                child.id(),
            );
            log.started();
            *FFMPEG_SUPERVISOR.lock().await = Some(FfmpegProcess {
                children: vec![FfmpegChild {
                    child: child.into(),
                    log,
                }],
                ..empty_process(session)
            });
            assert_eq!(wait_ffmpeg_session(session).await.unwrap().code(), Some(7));

            let session = FfmpegSession {
                run: 53,
                ordinal: 53,
            };
            let child = FFMPEG_SUPERVISOR.spawn(&mut sleeper()).unwrap();
            let child = test_child(child, session);
            child.log.started();
            *FFMPEG_SUPERVISOR.lock().await = Some(FfmpegProcess {
                children: vec![child],
                ..empty_process(session)
            });
            let generation = stop_restart_generation();
            stop_ffmpeg().await;
            assert!(FFMPEG_SUPERVISOR.lock().await.is_none());
            assert!(was_manual_stop());
            assert!(stop_restart_generation() > generation);
            clear_manual_stop();
        })
    });
    assert!(output.contains("_52 缓存 进程已启动（pid "));
    assert_eq!(output.matches("进程异常退出").count(), 1);
    assert_eq!(output.matches("exit=7").count(), 1);
    assert!(output.contains("_53 ffmpeg 子进程已停止；原因：主动停止请求"));
    assert!(!output.contains("Some("));
    assert!(!output.contains("None"));
    assert!(!output.contains("ExitStatus("));
}

#[test]
fn stalls_and_idle_drain_keep_role_duration_and_severity() {
    let output = capture_logs(|| {
        let context = test_context(FfmpegSession {
            run: 54,
            ordinal: 54,
        });
        let uptime = || Some("2小时7分".to_string());
        log_stuck(
            &context,
            StuckReason::NoStats {
                elapsed_secs: 31,
                source: "HLS 缓存写入",
            },
            uptime(),
        );
        log_stuck(
            &context,
            StuckReason::StreamTimeFrozen { elapsed_secs: 12 },
            uptime(),
        );
        log_stuck(
            &context,
            StuckReason::LowSpeed { elapsed_secs: 65 },
            uptime(),
        );
        // A cache-only session has no push clock: the aside is dropped
        // rather than printing a made-up duration.
        log_stuck(&context, StuckReason::IdleDrain { elapsed_secs: 10 }, None);
    });
    let records: Vec<_> = output.lines().collect();
    assert_eq!(records.len(), 4);
    assert!(records[..3].iter().all(|line| line.starts_with("ERROR")));
    assert!(records[0].contains("_54 HLS 缓存写入 停滞"));
    assert!(records[0].contains("停滞（31秒 无 stats 输出；已推流 2小时7分）"));
    assert!(records[1].contains("推流停滞（12秒 流时间未推进；已推流 2小时7分）"));
    assert!(records[2].contains("推流停滞（1分5秒 速度低于 0.98；已推流 2小时7分）"));
    assert!(records[3].trim_start().starts_with("INFO"));
    assert!(
        records[3].contains("推流排空（10秒 无数据）：准备停止进程"),
        "a cache-only stall prints no push uptime: {}",
        records[3]
    );
}

#[cfg(unix)]
#[test]
fn unavailable_pid_and_signal_exit_have_explicit_human_values() {
    use std::os::unix::process::ExitStatusExt;
    let output = capture_logs(|| {
        let context = ChildLogContext::new(
            &test_context(FfmpegSession {
                run: 56,
                ordinal: 56,
            }),
            ChildRole::Ingest,
            None,
        );
        context.started();
        context.exited(&std::process::ExitStatus::from_raw(15));
    });
    assert!(output.contains("_56 摄取 进程已启动（pid 未知）"));
    assert!(output.contains("进程异常退出（pid 未知）signal=15"));
    assert!(!output.contains("Some("));
    assert!(!output.contains("None"));
    assert!(!output.contains("ExitStatus("));
}

#[tokio::test]
async fn replacing_session_cancels_its_sleeping_workers() {
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (dropped_tx, dropped_rx) = tokio::sync::oneshot::channel::<()>();
    let mut old = empty_process(FfmpegSession { run: 1, ordinal: 1 });
    old.tasks.0.push(tokio::spawn(async move {
        let _on_drop = dropped_tx;
        started_tx.send(()).unwrap();
        std::future::pending::<()>().await;
    }));
    started_rx.await.unwrap();
    let mut supervisor = Some(old);
    let _ = supervisor.replace(empty_process(FfmpegSession { run: 2, ordinal: 2 }));
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(1), dropped_rx)
            .await
            .unwrap()
            .is_err()
    );
    assert!(matching_process(&mut supervisor, FfmpegSession { run: 1, ordinal: 1 }).is_none());
    assert_eq!(
        supervisor.as_ref().unwrap().session,
        FfmpegSession { run: 2, ordinal: 2 }
    );
}

#[test]
fn stale_session_cannot_register_a_worker_for_replacement() {
    run_supervisor_test(async {
        *FFMPEG_SUPERVISOR.lock().await = Some(empty_process(FfmpegSession { run: 2, ordinal: 2 }));
        assert!(
            crate::webui::api::current_network_status()
                .await
                .ffmpeg_running
        );
        let called = Arc::new(AtomicBool::new(false));
        let worker_called = called.clone();
        assert!(!stop_ffmpeg_session(FfmpegSession { run: 1, ordinal: 1 }).await);
        let stale_called = called.clone();
        assert!(
            !transition_ffmpeg_session(FfmpegSession { run: 1, ordinal: 1 }, async move {
                stale_called.store(true, Ordering::SeqCst);
                true
            })
            .await
        );
        assert!(
            !transition_ffmpeg_session(FfmpegSession { run: 2, ordinal: 2 }, async { false }).await
        );
        spawn_session_task(FfmpegSession { run: 1, ordinal: 1 }, async move {
            worker_called.store(true, Ordering::SeqCst);
        })
        .await;
        tokio::task::yield_now().await;
        assert!(!called.load(Ordering::SeqCst));
        let process = FFMPEG_SUPERVISOR.lock().await.take().unwrap();
        assert_eq!(process.session, FfmpegSession { run: 2, ordinal: 2 });
        assert!(process.tasks.0.is_empty());
        // A remote publisher can keep the room live after this local session
        // ends. The status API must still advertise an idle local publisher.
        let network = crate::webui::api::current_network_status().await;
        assert!(!network.ffmpeg_running);
        assert!(network.stream_bitrate_history.is_empty());
    });
}

lazy_static::lazy_static! {
    static ref FFMPEG_COUNTER_TEST_LOCK: StdMutex<()> = StdMutex::new(());
}

#[cfg(target_os = "linux")]
async fn wait_exited(pid: u32) -> bool {
    for _ in 0..100 {
        // A zombie no longer publishes; only its parent's reaper is pending.
        let exited = std::fs::read_to_string(format!("/proc/{pid}/stat")).map_or(true, |stat| {
            stat.rsplit_once(')')
                .is_some_and(|(_, fields)| fields.trim_start().starts_with('Z'))
        });
        if exited {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    false
}

/// Fencing resets the shared counters, and the process supervisor is global,
/// so these tests hold the counter lock for the whole runtime.
pub(super) fn run_supervisor_test(test: impl Future<Output = ()>) {
    let _guard = FFMPEG_COUNTER_TEST_LOCK.lock().unwrap();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(test);
}

#[test]
fn fence_finishes_teardown_and_releases_locks_before_writing_logs() {
    use tracing::instrument::WithSubscriber;

    let supervisor = Arc::new(ProcessSupervisor::default());
    let log_supervisor = Arc::clone(&supervisor);
    let writes = Arc::new(AtomicU64::new(0));
    let log_writes = Arc::clone(&writes);
    let released = Arc::new(AtomicBool::new(true));
    let log_released = Arc::clone(&released);
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_target(false)
        .with_writer(move || {
            let stopped = log_supervisor
                .process
                .try_lock()
                .is_ok_and(|process| process.is_none());
            let unlocked = log_supervisor.fence_lock.try_lock().is_ok();
            log_released.fetch_and(
                stopped && unlocked && !*log_supervisor.fencing.borrow(),
                Ordering::SeqCst,
            );
            log_writes.fetch_add(1, Ordering::SeqCst);
            std::io::sink()
        })
        .finish();
    run_supervisor_test(async {
        // Another test can reach this callsite without a subscriber first.
        let earlier = ProcessSupervisor::default();
        *earlier.lock().await = Some(empty_process(FfmpegSession {
            run: 58,
            ordinal: 58,
        }));
        earlier
            .fence()
            .with_subscriber(tracing::Dispatch::none())
            .await;

        // Register only after acquiring the shared test lock. Otherwise an
        // unscoped fence can cache Interest::never while this test waits,
        // and entering our already-registered subscriber will not rebuild it.
        async {
            *supervisor.lock().await = Some(empty_process(FfmpegSession {
                run: 59,
                ordinal: 59,
            }));
            supervisor.fence().await;
        }
        .with_subscriber(subscriber)
        .await;
    });
    assert!(writes.load(Ordering::SeqCst) > 0);
    assert!(released.load(Ordering::SeqCst));
}

#[cfg(target_os = "linux")]
fn run_fence_test(test: impl Future<Output = ()>) {
    run_supervisor_test(test);
}

#[cfg(target_os = "linux")]
fn sleeper() -> Command {
    let mut command = Command::new("sleep");
    command.arg("1000").kill_on_drop(true);
    command
}

#[cfg(target_os = "linux")]
#[test]
fn supervisor_stop_preserves_reason_and_exit_status() {
    run_supervisor_test(async {
        for (index, reason) in [
            Some(FfmpegStopReason::IdleDrain),
            Some(FfmpegStopReason::Stalled),
            Some(FfmpegStopReason::StartupFailed),
            None,
        ]
        .into_iter()
        .enumerate()
        {
            let session = FfmpegSession {
                run: 89 + index as u64,
                ordinal: 89 + index as u64,
            };
            let history = FfmpegRunHistory::default();
            let identity =
                FfmpegStreamIdentity::new("jp", "YT", "示例频道001", "example-channel-001")
                    .with_history(history.clone());
            let context = SessionLogContext::new(identity, session);
            let supervisor = ProcessSupervisor::default();
            let child = supervisor.spawn(&mut sleeper()).unwrap();
            let pid = child.id().unwrap();
            let mut process = empty_process(session);
            process.log = context.clone();
            process.children.push(FfmpegChild {
                child: child.into(),
                log: ChildLogContext::new(
                    &context,
                    ChildRole::Ffmpeg(FfmpegStatsRole::Push),
                    Some(pid),
                ),
            });
            *supervisor.lock().await = Some(process);

            assert!(
                supervisor
                    .stop_matching(Some(session), false, reason, async {})
                    .await
            );

            let exit = history.exit(None);
            assert!(exit.status.is_some_and(|status| !status.success()));
            assert_eq!(exit.stop_reason, reason);
            assert!(exit.terminated_by_supervisor);
            assert!(wait_exited(pid).await);
        }
    });
}

#[cfg(target_os = "linux")]
#[test]
fn supervisor_drain_keeps_the_failure_of_an_already_exited_child() {
    run_supervisor_test(async {
        let supervisor = ProcessSupervisor::default();
        let session = FfmpegSession {
            run: 93,
            ordinal: 93,
        };
        let history = FfmpegRunHistory::default();
        let context = SessionLogContext::new(
            FfmpegStreamIdentity::new("jp", "YT", "示例频道001", "example-channel-001")
                .with_history(history.clone()),
            session,
        );
        let mut command = Command::new("sh");
        command.args(["-c", "exit 7"]).kill_on_drop(true);
        let mut child = supervisor.spawn(&mut command).unwrap();
        let pid = child.id();
        assert_eq!(child.wait().await.unwrap().code(), Some(7));
        let mut process = empty_process(session);
        process.log = context.clone();
        process.children.push(FfmpegChild {
            child: child.into(),
            log: ChildLogContext::new(&context, ChildRole::Ffmpeg(FfmpegStatsRole::Push), pid),
        });
        *supervisor.lock().await = Some(process);

        assert!(
            supervisor
                .stop_matching(
                    Some(session),
                    false,
                    Some(FfmpegStopReason::IdleDrain),
                    async {}
                )
                .await
        );
        let exit = history.exit(None);
        assert_eq!(exit.status.unwrap().code(), Some(7));
        assert_eq!(exit.stop_reason, None);
        assert!(!exit.terminated_by_supervisor);
    });
}

#[cfg(target_os = "linux")]
#[test]
fn stalled_stop_remains_failure_when_a_child_already_exited_successfully() {
    run_supervisor_test(async {
        let supervisor = ProcessSupervisor::default();
        let session = FfmpegSession {
            run: 95,
            ordinal: 95,
        };
        let history = FfmpegRunHistory::default();
        let context = SessionLogContext::new(
            FfmpegStreamIdentity::new("jp", "YT", "示例频道001", "example-channel-001")
                .with_history(history.clone()),
            session,
        );

        let mut completed_command = Command::new("sh");
        completed_command.args(["-c", "exit 0"]).kill_on_drop(true);
        let mut completed_child = supervisor.spawn(&mut completed_command).unwrap();
        let completed_pid = completed_child.id();
        assert!(completed_child.wait().await.unwrap().success());

        let running_child = supervisor.spawn(&mut sleeper()).unwrap();
        let running_pid = running_child.id().unwrap();
        let mut process = empty_process(session);
        process.log = context.clone();
        process.children.extend([
            FfmpegChild {
                child: completed_child.into(),
                log: ChildLogContext::new(
                    &context,
                    ChildRole::Ffmpeg(FfmpegStatsRole::Cache),
                    completed_pid,
                ),
            },
            FfmpegChild {
                child: running_child.into(),
                log: ChildLogContext::new(
                    &context,
                    ChildRole::Ffmpeg(FfmpegStatsRole::Push),
                    Some(running_pid),
                ),
            },
        ]);
        assert!(process.try_exit().unwrap().unwrap().success());
        *supervisor.lock().await = Some(process);

        assert!(
            supervisor
                .stop_matching(
                    Some(session),
                    false,
                    Some(FfmpegStopReason::Stalled),
                    async {},
                )
                .await
        );

        let exit = history.exit(None);
        assert!(exit.status.unwrap().success());
        assert_eq!(exit.stop_reason, Some(FfmpegStopReason::Stalled));
        assert!(!exit.terminated_by_supervisor);
    });
}

#[cfg(target_os = "linux")]
#[test]
fn later_child_exit_before_cleanup_does_not_hide_natural_failure() {
    use std::os::unix::process::ExitStatusExt;
    run_supervisor_test(async {
        let supervisor = ProcessSupervisor::default();
        let session = FfmpegSession {
            run: 94,
            ordinal: 94,
        };
        let history = FfmpegRunHistory::default();
        let context = SessionLogContext::new(
            FfmpegStreamIdentity::new("jp", "YT", "示例频道001", "example-channel-001")
                .with_history(history.clone()),
            session,
        );

        let mut failed_command = Command::new("sh");
        failed_command.args(["-c", "exit 7"]).kill_on_drop(true);
        let mut failed_child = supervisor.spawn(&mut failed_command).unwrap();
        let failed_pid = failed_child.id();
        let failed_status = failed_child.wait().await.unwrap();
        assert_eq!(failed_status.code(), Some(7));

        let running_child = supervisor.spawn(&mut sleeper()).unwrap();
        let running_pid = running_child.id().unwrap();
        let mut process = empty_process(session);
        process.log = context.clone();
        process.children.extend([
            FfmpegChild {
                child: failed_child.into(),
                log: ChildLogContext::new(
                    &context,
                    ChildRole::Ffmpeg(FfmpegStatsRole::Push),
                    failed_pid,
                ),
            },
            FfmpegChild {
                child: running_child.into(),
                log: ChildLogContext::new(
                    &context,
                    ChildRole::Ffmpeg(FfmpegStatsRole::Cache),
                    Some(running_pid),
                ),
            },
        ]);
        assert_eq!(process.try_exit().unwrap().unwrap().code(), Some(7));
        assert_eq!(history.exit(None).status.unwrap().code(), Some(7));

        unsafe {
            assert_eq!(libc::kill(running_pid as libc::pid_t, libc::SIGKILL), 0);
        }
        assert_eq!(
            process.children[1].child.wait().await.unwrap().signal(),
            Some(libc::SIGKILL)
        );

        *supervisor.lock().await = Some(process);
        assert!(
            supervisor
                .stop_matching(
                    Some(session),
                    false,
                    Some(FfmpegStopReason::IdleDrain),
                    async {},
                )
                .await
        );

        let exit = history.exit(None);
        assert_eq!(exit.status.unwrap().code(), Some(7));
        assert_eq!(exit.stop_reason, None);
        assert!(!exit.terminated_by_supervisor);
    });
}

#[cfg(target_os = "linux")]
#[test]
fn fence_kills_every_publisher_while_preparation_holds_the_supervisor() {
    use tokio::io::AsyncBufReadExt;
    run_fence_test(async {
        let supervisor = Arc::new(ProcessSupervisor::default());
        let publisher = supervisor.spawn(&mut sleeper()).unwrap();
        let mut ingest = Command::new("sh");
        configure_ingest_process_group(&mut ingest);
        ingest
            .args(["-c", "sleep 1000 & echo $!; wait"])
            .kill_on_drop(true)
            .stdout(Stdio::piped());
        let mut ingest = supervisor.spawn(&mut ingest).unwrap();
        let mut muxer = String::new();
        tokio::io::BufReader::new(ingest.stdout.take().unwrap())
            .read_line(&mut muxer)
            .await
            .unwrap();
        let pids = [
            publisher.id().unwrap(),
            ingest.id().unwrap(),
            muxer.trim().parse().unwrap(),
        ];
        let session = FfmpegSession {
            run: u64::MAX,
            ordinal: u64::MAX,
        };
        *supervisor.lock().await = Some(FfmpegProcess {
            session,
            log: test_context(session),
            tasks: SessionTasks::default(),
            children: vec![test_child(publisher, session)],
            ingest: Some(IngestProcess(
                ingest.into(),
                ChildLogContext::new(&test_context(session), ChildRole::Ingest, Some(pids[1])),
            )),
            pid: Some(pids[0]),
            cache_dir: None,
            capture: frame::Launch::default(),
            _warning_owner: None,
            #[cfg(target_os = "linux")]
            restart_guardian: None,
        });
        let (held_tx, held_rx) = tokio::sync::oneshot::channel();
        let preparing = tokio::spawn({
            let supervisor = supervisor.clone();
            async move {
                supervisor
                    .transition(session, async move {
                        held_tx.send(()).unwrap();
                        std::future::pending::<bool>().await
                    })
                    .await
            }
        });
        held_rx.await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), supervisor.fence())
            .await
            .expect("fence must not wait for preparation holding the supervisor");
        assert!(!preparing.await.unwrap());
        assert!(supervisor.lock().await.is_none());
        for pid in pids {
            assert!(wait_exited(pid).await, "publisher {pid} survived the fence");
        }
    });
}

#[cfg(target_os = "linux")]
#[test]
fn fence_ffmpeg_kills_a_publisher_while_preparation_holds_the_process_supervisor() {
    run_fence_test(async {
        let publisher = FFMPEG_SUPERVISOR.spawn(&mut sleeper()).unwrap();
        let pid = publisher.id().unwrap();
        let session = FfmpegSession {
            run: u64::MAX,
            ordinal: u64::MAX,
        };
        *FFMPEG_SUPERVISOR.lock().await = Some(FfmpegProcess {
            session,
            log: test_context(session),
            tasks: SessionTasks::default(),
            children: vec![test_child(publisher, session)],
            ingest: None,
            pid: Some(pid),
            cache_dir: None,
            capture: frame::Launch::default(),
            _warning_owner: None,
            #[cfg(target_os = "linux")]
            restart_guardian: None,
        });
        let (held_tx, held_rx) = tokio::sync::oneshot::channel();
        let preparing = tokio::spawn(async move {
            transition_ffmpeg_session(session, async move {
                held_tx.send(()).unwrap();
                std::future::pending::<bool>().await
            })
            .await
        });
        held_rx.await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), fence_ffmpeg())
            .await
            .expect("fence_ffmpeg must not wait for preparation holding the process supervisor");
        assert!(!preparing.await.unwrap());
        assert!(FFMPEG_SUPERVISOR.lock().await.is_none());
        assert!(
            wait_exited(pid).await,
            "publisher {pid} survived fence_ffmpeg"
        );
    });
}

#[cfg(target_os = "linux")]
#[test]
fn fence_closes_the_unregistered_spawn_window() {
    run_fence_test(async {
        let supervisor = Arc::new(ProcessSupervisor::default());
        // Startup has spawned a child but not registered it yet.
        let (spawned_tx, spawned_rx) = tokio::sync::oneshot::channel();
        let startup = tokio::spawn({
            let supervisor = supervisor.clone();
            async move {
                supervisor
                    .interruptible(async {
                        let _held = supervisor.lock().await;
                        let child = supervisor.spawn(&mut sleeper()).unwrap();
                        spawned_tx.send(child.id().unwrap()).unwrap();
                        std::future::pending::<()>().await;
                        drop(child);
                    })
                    .await
            }
        });
        let pid = spawned_rx.await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), supervisor.fence())
            .await
            .expect("fence must cancel startup holding the supervisor");
        assert!(startup.await.unwrap().is_none());
        assert!(wait_exited(pid).await, "unregistered child {pid} survived");

        // A worker already holding the lock (the delayed cache reader)
        // cannot admit a new publisher once the fence has begun.
        let (locked_tx, locked_rx) = tokio::sync::oneshot::channel();
        let registering = tokio::spawn({
            let supervisor = supervisor.clone();
            async move {
                let _held = supervisor.lock().await;
                locked_tx.send(()).unwrap();
                while !*supervisor.fencing.borrow() {
                    tokio::task::yield_now().await;
                }
                supervisor.spawn(&mut sleeper()).map(|child| child.id())
            }
        });
        locked_rx.await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), supervisor.fence())
            .await
            .expect("fence must finish once the registering worker yields");
        let error = registering.await.unwrap().unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::Interrupted);
    });
}

#[test]
fn network_idle_requires_both_paths_in_cache_mode() {
    assert!(!is_network_transfer_idle(true, false, 0.0, 0.0));
    assert!(!is_network_transfer_idle(true, true, 500.0, 0.0));
    assert!(!is_network_transfer_idle(true, true, 0.0, 500.0));
    assert!(is_network_transfer_idle(true, true, 0.0, 0.0));
}

#[test]
fn network_idle_direct_mode_uses_push_only() {
    assert!(
        frozen_clock_is_a_stall(false, false),
        "data flowing: a real wedge"
    );
    assert!(
        !frozen_clock_is_a_stall(true, false),
        "cache mode never judges by clock"
    );
    assert!(
        !frozen_clock_is_a_stall(false, true) && !frozen_clock_is_a_stall(true, true),
        "an idle transfer is the source ending, not a stall"
    );
    assert!(!is_network_transfer_idle(false, true, 500.0, 999.0));
    assert!(is_network_transfer_idle(false, true, 0.0, 999.0));
}
#[test]
fn push_stats_update_preserves_previous_bitrate_when_sparse() {
    let mut display = FfmpegStatsDisplay::default();

    display.update(
        FfmpegStatsRole::Push,
        FfmpegStatsSample {
            frame: Some(60),
            fps: Some(60.0),
            time: Some("00:00:01.00".to_string()),
            bitrate: Some("6.00 Mb/s".to_string()),
            bitrate_kbps: Some(6_000.0),
            speed: Some(1.0),
            stream_time_secs: Some(1),
            ..FfmpegStatsSample::default()
        },
    );
    display.update(
        FfmpegStatsRole::Push,
        FfmpegStatsSample {
            frame: Some(120),
            fps: Some(60.0),
            time: Some("00:00:02.00".to_string()),
            speed: Some(1.0),
            stream_time_secs: Some(2),
            ..FfmpegStatsSample::default()
        },
    );

    let push = display.push.expect("push stats should be initialized");
    assert_eq!(push.frame, Some(120));
    assert_eq!(push.bitrate.as_deref(), Some("6.00 Mb/s"));
    assert_eq!(push.bitrate_kbps, Some(6_000.0));
}

#[test]
fn network_history_is_sampled_without_a_tty() {
    let mut display = FfmpegStatsDisplay {
        enabled: false,
        ..FfmpegStatsDisplay::default()
    };

    display.update(
        FfmpegStatsRole::Push,
        FfmpegStatsSample {
            bitrate: Some("1.50 Mb/s".to_string()),
            bitrate_kbps: Some(1_500.0),
            time: Some("00:00:01.00".to_string()),
            stream_time_secs: Some(1),
            speed: Some(1.0),
            ..FfmpegStatsSample::default()
        },
    );

    assert_eq!(display.push_history, vec![1_500.0]);
    assert_eq!(display.cache_history, vec![0.0]);
    assert_eq!(display.rendered_lines, 0);
}

#[test]
fn network_history_caps_at_limit() {
    let mut display = FfmpegStatsDisplay {
        enabled: false,
        ..FfmpegStatsDisplay::default()
    };

    for index in 0..(NETWORK_HISTORY_LIMIT + 5) {
        display.last_history_sample_ms = 0;
        display.update(
            FfmpegStatsRole::Push,
            FfmpegStatsSample {
                bitrate_kbps: Some(index as f32),
                time: Some("00:00:01.00".to_string()),
                stream_time_secs: Some(1),
                ..FfmpegStatsSample::default()
            },
        );
    }

    assert_eq!(display.push_history.len(), NETWORK_HISTORY_LIMIT);
    assert_eq!(display.push_history[0], 5.0);
    assert_eq!(
        display.push_history[NETWORK_HISTORY_LIMIT - 1],
        (NETWORK_HISTORY_LIMIT + 4) as f32
    );
}

#[test]
fn total_byte_counter_ignores_non_monotonic_push_samples() {
    let _guard = FFMPEG_COUNTER_TEST_LOCK.lock().unwrap();
    reset_ffmpeg_tracking_state();
    FFMPEG_TOTAL_BYTES.store(2_000, Ordering::Relaxed);
    FFMPEG_LAST_SAMPLE_MS.store(now_millis().saturating_sub(1_000), Ordering::Relaxed);
    FFMPEG_BITRATE_KBPS.store(6_000.0_f32.to_bits(), Ordering::Relaxed);

    let bitrate = update_network_counters_from_total_bytes(FfmpegStatsRole::Push, 1_500);

    assert_eq!(bitrate, Some(6_000.0));
    assert_eq!(FFMPEG_TOTAL_BYTES.load(Ordering::Relaxed), 2_000);
    assert_eq!(f32_from_atomic_bits(&FFMPEG_BITRATE_KBPS), Some(6_000.0));
}

#[test]
fn total_byte_counter_ignores_too_fast_push_samples() {
    let _guard = FFMPEG_COUNTER_TEST_LOCK.lock().unwrap();
    reset_ffmpeg_tracking_state();
    FFMPEG_TOTAL_BYTES.store(1_000, Ordering::Relaxed);
    FFMPEG_LAST_SAMPLE_MS.store(now_millis(), Ordering::Relaxed);
    FFMPEG_BITRATE_KBPS.store(6_000.0_f32.to_bits(), Ordering::Relaxed);

    let bitrate = update_network_counters_from_total_bytes(FfmpegStatsRole::Push, 2_000);

    assert_eq!(bitrate, Some(6_000.0));
    assert_eq!(FFMPEG_TOTAL_BYTES.load(Ordering::Relaxed), 2_000);
    assert_eq!(f32_from_atomic_bits(&FFMPEG_BITRATE_KBPS), Some(6_000.0));
}

#[test]
fn cache_stats_update_merges_sparse_samples() {
    let mut display = FfmpegStatsDisplay::default();

    display.update(
        FfmpegStatsRole::Cache,
        FfmpegStatsSample {
            time: Some("00:00:01.00".to_string()),
            stream_time_secs: Some(1),
            speed: Some(1.0),
            ..FfmpegStatsSample::default()
        },
    );
    display.update(
        FfmpegStatsRole::Cache,
        FfmpegStatsSample {
            bitrate: Some("2.00 Mbps".to_string()),
            bitrate_kbps: Some(2_000.0),
            ..FfmpegStatsSample::default()
        },
    );

    let cache = display.cache.expect("cache stats should be initialized");
    assert_eq!(cache.time.as_deref(), Some("00:00:01.00"));
    assert_eq!(cache.stream_time_secs, Some(1));
    assert_eq!(cache.speed, Some(1.0));
    assert_eq!(cache.bitrate.as_deref(), Some("2.00 Mbps"));
    assert_eq!(cache.bitrate_kbps, Some(2_000.0));
}

#[test]
fn cache_bitrate_update_preserves_progress_fields() {
    let mut display = FfmpegStatsDisplay::default();
    display.update(
        FfmpegStatsRole::Cache,
        FfmpegStatsSample {
            time: Some("00:00:02.00".to_string()),
            stream_time_secs: Some(2),
            speed: Some(0.99),
            ..FfmpegStatsSample::default()
        },
    );

    display.update_cache_bitrate(1_500.0);

    let cache = display.cache.expect("cache stats should be initialized");
    assert_eq!(cache.time.as_deref(), Some("00:00:02.00"));
    assert_eq!(cache.stream_time_secs, Some(2));
    assert_eq!(cache.speed, Some(0.99));
    assert_eq!(cache.bitrate_kbps, Some(1_500.0));
}

#[test]
fn cache_byte_tracker_records_growth_without_counting_shrink() {
    let mut tracker = CacheByteTracker::new(PathBuf::from("/tmp/cache-byte-tracker-test"));
    let path = PathBuf::from("segment.ts");

    assert_eq!(tracker.record_file_size(path.clone(), 100, 1), 100);
    assert_eq!(tracker.record_file_size(path.clone(), 175, 2), 75);
    assert_eq!(tracker.record_file_size(path, 90, 3), 0);
}

#[test]
fn cache_byte_tracker_prunes_files_missing_from_current_scan() {
    let mut tracker = CacheByteTracker::new(PathBuf::from("/tmp/cache-byte-tracker-test"));
    let keep = PathBuf::from("keep.ts");
    let remove = PathBuf::from("remove.ts");

    tracker.record_file_size(keep.clone(), 100, 1);
    tracker.record_file_size(remove.clone(), 100, 1);
    tracker.record_file_size(keep.clone(), 120, 2);
    tracker.prune_unseen_files(2);

    assert!(tracker.file_sizes.contains_key(&keep));
    assert!(!tracker.file_sizes.contains_key(&remove));
}

#[test]
fn resumed_cache_tracker_counts_only_growth_after_its_new_baseline() {
    let directory = std::env::temp_dir().join(format!(
        "bilistream-cache-resume-{}-{}",
        std::process::id(),
        now_millis()
    ));
    std::fs::create_dir(&directory).unwrap();
    let segment = directory.join("segment.ts");
    std::fs::write(&segment, [0; 1024]).unwrap();
    let mut tracker = CacheByteTracker::new(directory.clone());
    tracker.resume_existing();
    assert!(tracker.samples.is_empty());
    assert_eq!(tracker.last_sample_ms, None);
    assert_eq!(tracker.sample().unwrap().1, 0);
    std::fs::write(&segment, [0; 1536]).unwrap();
    assert_eq!(tracker.sample().unwrap().1, 512);
    std::fs::remove_dir_all(directory).unwrap();
}
